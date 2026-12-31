//! Hall-pass persistence: destinations, templates, passes, and default seed rows.

use super::render::{default_active_widgets, default_idle_widgets};
use super::*;
use crate::api::ClientRepository;
use crate::interactive_data::{q, x, DVal};
use chrono::Utc;
use serde_json::{json, Value};
use uuid::Uuid;

pub async fn ensure_ready(repo: &ClientRepository) -> Result<(), String> {
    let dests = q(repo, "SELECT COUNT(*) FROM hall_pass_destinations", &[]).await?;
    if dests.first().and_then(|r| r[0].int()).unwrap_or(0) == 0 {
        let now = now();
        for (name, room, cap, mins, kiosk) in [
            ("Boys Bathroom — East", "East wing", 2, 5, 0),
            ("Nurse", "Health office", 3, 15, 1),
            ("Main Office", "Main office", 4, 10, 1),
        ] {
            x(
                repo,
                "INSERT INTO hall_pass_destinations (id, name, room_label, capacity, expected_minutes, has_kiosk, enabled, map_file, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,1,NULL,?7,?7)",
                &[DVal::t(Uuid::new_v4().to_string()), DVal::t(name), DVal::t(room), DVal::i(cap), DVal::i(mins), DVal::i(kiosk), DVal::t(&now)],
            )
            .await?;
        }
    }
    let templates = q(repo, "SELECT COUNT(*) FROM hall_pass_templates", &[]).await?;
    if templates.first().and_then(|r| r[0].int()).unwrap_or(0) == 0 {
        let now = now();
        let widgets =
            serde_json::to_string(&default_active_widgets(true)).unwrap_or_else(|_| "[]".into());
        let idle = serde_json::to_string(&default_idle_widgets()).unwrap_or_else(|_| "[]".into());
        x(
            repo,
            "INSERT INTO hall_pass_templates (id, name, preset, width, height, color_mode, dither, identifier_mode, show_qr, widgets_json, idle_widgets_json, created_at, updated_at) VALUES (?1,?2,'santek_se0420c1',400,300,'bw',0,'first_last_initial',1,?3,?4,?5,?5)",
            &[DVal::t(Uuid::new_v4().to_string()), DVal::t("Santek EZ Sign 4.2\" Hall Pass"), DVal::t(widgets), DVal::t(idle), DVal::t(&now)],
        )
        .await?;
    }
    Ok(())
}

pub fn now() -> String {
    Utc::now().to_rfc3339()
}

pub async fn list_destinations(repo: &ClientRepository) -> Result<Vec<Value>, String> {
    let rows = q(repo, "SELECT id, name, room_label, capacity, expected_minutes, has_kiosk, enabled, map_file, created_at, updated_at FROM hall_pass_destinations ORDER BY name", &[]).await?;
    let mut out = Vec::new();
    for row in rows {
        let id = row[0].s();
        let active = active_count(repo, &id).await?;
        let cap = row[3].int().unwrap_or(0);
        out.push(json!({
            "id": id,
            "name": row[1].s(),
            "room_label": row[2].s(),
            "capacity": cap,
            "expected_minutes": row[4].int().unwrap_or(10),
            "has_kiosk": row[5].int().unwrap_or(0) != 0,
            "enabled": row[6].int().unwrap_or(0) != 0,
            "has_map": row[7].text().filter(|s| !s.is_empty()).is_some(),
            "created_at": row[8].s(),
            "updated_at": row[9].s(),
            "active_count": active,
            "full": capacity_full(active, cap),
        }));
    }
    Ok(out)
}

pub async fn get_destination(repo: &ClientRepository, id: &str) -> Result<Option<Value>, String> {
    Ok(list_destinations(repo)
        .await?
        .into_iter()
        .find(|d| d["id"] == json!(id)))
}

pub async fn active_count(repo: &ClientRepository, destination_id: &str) -> Result<i64, String> {
    let rows = q(
        repo,
        "SELECT COUNT(*) FROM hall_pass_passes WHERE destination_id = ?1 AND status IN ('issued','at_destination','expired')",
        &[DVal::t(destination_id)],
    )
    .await?;
    Ok(rows.first().and_then(|r| r[0].int()).unwrap_or(0))
}

pub async fn upsert_destination(
    repo: &ClientRepository,
    id: Option<&str>,
    body: &Value,
) -> Result<Value, String> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Destination name is required")?;
    if name.len() > 80 {
        return Err("Destination name is too long".into());
    }
    let room = body
        .get("room_label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect::<String>();
    let capacity = body
        .get("capacity")
        .and_then(Value::as_i64)
        .unwrap_or(2)
        .clamp(1, 50);
    let expected = body
        .get("expected_minutes")
        .and_then(Value::as_i64)
        .unwrap_or(10)
        .clamp(1, 240);
    let has_kiosk = body
        .get("has_kiosk")
        .and_then(Value::as_bool)
        .unwrap_or(false) as i64;
    let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true) as i64;
    let stamp = now();
    let id = id
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let existing = q(
        repo,
        "SELECT id FROM hall_pass_destinations WHERE id = ?1",
        &[DVal::t(&id)],
    )
    .await?;
    if existing.is_empty() {
        x(
            repo,
            "INSERT INTO hall_pass_destinations (id, name, room_label, capacity, expected_minutes, has_kiosk, enabled, map_file, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,NULL,?8,?8)",
            &[DVal::t(&id), DVal::t(name), DVal::t(room), DVal::i(capacity), DVal::i(expected), DVal::i(has_kiosk), DVal::i(enabled), DVal::t(&stamp)],
        )
        .await?;
    } else {
        x(
            repo,
            "UPDATE hall_pass_destinations SET name=?2, room_label=?3, capacity=?4, expected_minutes=?5, has_kiosk=?6, enabled=?7, updated_at=?8 WHERE id=?1",
            &[DVal::t(&id), DVal::t(name), DVal::t(room), DVal::i(capacity), DVal::i(expected), DVal::i(has_kiosk), DVal::i(enabled), DVal::t(&stamp)],
        )
        .await?;
    }
    get_destination(repo, &id)
        .await?
        .ok_or_else(|| "Destination was not saved".into())
}

pub async fn delete_destination(repo: &ClientRepository, id: &str) -> Result<(), String> {
    let active = active_count(repo, id).await?;
    if active > 0 {
        return Err("Close or return active passes for this destination first".into());
    }
    x(
        repo,
        "DELETE FROM hall_pass_destinations WHERE id = ?1",
        &[DVal::t(id)],
    )
    .await?;
    let path = maps_dir().join(format!("{id}.png"));
    let _ = std::fs::remove_file(path);
    Ok(())
}

pub async fn save_map(repo: &ClientRepository, id: &str, png: &[u8]) -> Result<Value, String> {
    if get_destination(repo, id).await?.is_none() {
        return Err("Destination not found".into());
    }
    std::fs::create_dir_all(maps_dir()).map_err(|e| e.to_string())?;
    let file = format!("{id}.png");
    std::fs::write(maps_dir().join(&file), png).map_err(|e| e.to_string())?;
    x(
        repo,
        "UPDATE hall_pass_destinations SET map_file=?2, updated_at=?3 WHERE id=?1",
        &[DVal::t(id), DVal::t(&file), DVal::t(now())],
    )
    .await?;
    get_destination(repo, id)
        .await?
        .ok_or_else(|| "Destination not found".into())
}

pub fn load_map(id: &str) -> Option<Vec<u8>> {
    std::fs::read(maps_dir().join(format!("{id}.png"))).ok()
}

pub async fn list_templates(repo: &ClientRepository) -> Result<Vec<Value>, String> {
    let rows = q(repo, "SELECT id, name, preset, width, height, color_mode, dither, identifier_mode, show_qr, widgets_json, idle_widgets_json, created_at, updated_at FROM hall_pass_templates ORDER BY updated_at DESC", &[]).await?;
    Ok(rows.into_iter().map(template_from_row).collect())
}

pub async fn get_template(repo: &ClientRepository, id: &str) -> Result<Option<Value>, String> {
    let rows = q(repo, "SELECT id, name, preset, width, height, color_mode, dither, identifier_mode, show_qr, widgets_json, idle_widgets_json, created_at, updated_at FROM hall_pass_templates WHERE id = ?1", &[DVal::t(id)]).await?;
    Ok(rows.into_iter().next().map(template_from_row))
}

fn template_from_row(row: Vec<DVal>) -> Value {
    let mut widgets = serde_json::from_str::<Value>(&row[9].s()).unwrap_or(json!([]));
    crate::line_shape::convert_widgets(&mut widgets);
    let mut idle_widgets = serde_json::from_str::<Value>(&row[10].s()).unwrap_or(json!([]));
    crate::line_shape::convert_widgets(&mut idle_widgets);
    json!({
        "id": row[0].s(),
        "name": row[1].s(),
        "preset": row[2].s(),
        "width": row[3].int().unwrap_or(400),
        "height": row[4].int().unwrap_or(300),
        "color_mode": row[5].s(),
        "dither": row[6].int().unwrap_or(0) != 0,
        "identifier_mode": normalize_identifier_mode(&row[7].s()),
        "show_qr": row[8].int().unwrap_or(1) != 0,
        "widgets": widgets,
        "idle_widgets": idle_widgets,
        "created_at": row[11].s(),
        "updated_at": row[12].s(),
        "type": "hall_pass",
    })
}

pub async fn save_template(
    repo: &ClientRepository,
    id: Option<&str>,
    body: &Value,
) -> Result<Value, String> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("E-Paper Hall Pass");
    let preset = body
        .get("preset")
        .and_then(Value::as_str)
        .unwrap_or("santek_se0420c1");
    let preset_info = preset_by_id(preset);
    let mut width = body
        .get("width")
        .and_then(Value::as_i64)
        .unwrap_or(preset_info.map(|p| p.width as i64).unwrap_or(400));
    let mut height = body
        .get("height")
        .and_then(Value::as_i64)
        .unwrap_or(preset_info.map(|p| p.height as i64).unwrap_or(300));
    let mut color = body
        .get("color_mode")
        .and_then(Value::as_str)
        .unwrap_or(preset_info.map(|p| p.color_mode).unwrap_or("bw"))
        .to_string();
    if preset != "custom" {
        if let Some(p) = preset_info {
            width = p.width as i64;
            height = p.height as i64;
            color = p.color_mode.to_string();
        }
    }
    width = width.clamp(64, 800);
    height = height.clamp(64, 800);
    if color != "bwr" {
        color = "bw".into();
    }
    let dither = body.get("dither").and_then(Value::as_bool).unwrap_or(false) as i64;
    let identifier = normalize_identifier_mode(
        body.get("identifier_mode")
            .and_then(Value::as_str)
            .unwrap_or(IDENTIFIER_FIRST_LAST_INITIAL),
    );
    let show_qr = body.get("show_qr").and_then(Value::as_bool).unwrap_or(true) as i64;
    let widgets = body
        .get("widgets")
        .cloned()
        .unwrap_or_else(|| json!(default_active_widgets(show_qr != 0)));
    let idle = body
        .get("idle_widgets")
        .cloned()
        .unwrap_or_else(|| json!(default_idle_widgets()));
    let stamp = now();
    let id = id
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let existing = q(
        repo,
        "SELECT id FROM hall_pass_templates WHERE id = ?1",
        &[DVal::t(&id)],
    )
    .await?;
    if existing.is_empty() {
        x(
            repo,
            "INSERT INTO hall_pass_templates (id, name, preset, width, height, color_mode, dither, identifier_mode, show_qr, widgets_json, idle_widgets_json, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12)",
            &[DVal::t(&id), DVal::t(name), DVal::t(preset), DVal::i(width), DVal::i(height), DVal::t(&color), DVal::i(dither), DVal::t(identifier), DVal::i(show_qr), DVal::t(widgets.to_string()), DVal::t(idle.to_string()), DVal::t(&stamp)],
        )
        .await?;
    } else {
        x(
            repo,
            "UPDATE hall_pass_templates SET name=?2, preset=?3, width=?4, height=?5, color_mode=?6, dither=?7, identifier_mode=?8, show_qr=?9, widgets_json=?10, idle_widgets_json=?11, updated_at=?12 WHERE id=?1",
            &[DVal::t(&id), DVal::t(name), DVal::t(preset), DVal::i(width), DVal::i(height), DVal::t(&color), DVal::i(dither), DVal::t(identifier), DVal::i(show_qr), DVal::t(widgets.to_string()), DVal::t(idle.to_string()), DVal::t(&stamp)],
        )
        .await?;
    }
    get_template(repo, &id)
        .await?
        .ok_or_else(|| "Template was not saved".into())
}

pub async fn delete_template(repo: &ClientRepository, id: &str) -> Result<(), String> {
    x(
        repo,
        "DELETE FROM hall_pass_templates WHERE id = ?1",
        &[DVal::t(id)],
    )
    .await?;
    Ok(())
}

pub async fn default_template(repo: &ClientRepository) -> Result<Value, String> {
    if let Some(first) = list_templates(repo).await?.into_iter().next() {
        return Ok(first);
    }
    save_template(repo, None, &json!({})).await
}

fn pass_from_row(row: &[DVal], dest: Option<&Value>, now: chrono::DateTime<Utc>) -> Value {
    let status = row[6].s();
    let issued_at = row[7].s();
    let expected_minutes = dest
        .and_then(|d| d["expected_minutes"].as_i64())
        .unwrap_or(10);
    let overdue = is_overdue(&status, &issued_at, expected_minutes, now);
    let elapsed = parse_rfc3339(&issued_at)
        .map(|t| (now - t).num_seconds().max(0))
        .unwrap_or(0);
    json!({
        "id": row[0].s(),
        "pass_code": row[1].s(),
        "student_name": row[2].s(),
        "destination_id": row[3].s(),
        "destination_name": dest.and_then(|d| d["name"].as_str()).unwrap_or(""),
        "has_kiosk": dest.and_then(|d| d["has_kiosk"].as_bool()).unwrap_or(false),
        "origin_room": row[4].s(),
        "template_id": row[5].text(),
        "status": status,
        "display_status": display_status(&row[6].s(), overdue),
        "overdue": overdue,
        "issued_at": issued_at,
        "arrived_at": row[8].text(),
        "returned_at": row[9].text(),
        "cancelled_at": row[10].text(),
        "expected_return_at": row[11].s(),
        "override_capacity": row[12].int().unwrap_or(0) != 0,
        "writer_transport": row[13].s(),
        "issued_by": row[14].text(),
        "elapsed_seconds": elapsed,
        "expected_minutes": expected_minutes,
    })
}

async fn load_pass_row(repo: &ClientRepository, id: &str) -> Result<Option<Vec<DVal>>, String> {
    let rows = q(repo, "SELECT id, pass_code, student_name, destination_id, origin_room, template_id, status, issued_at, arrived_at, returned_at, cancelled_at, expected_return_at, override_capacity, writer_transport, issued_by, closed_by FROM hall_pass_passes WHERE id = ?1", &[DVal::t(id)]).await?;
    Ok(rows.into_iter().next())
}

pub async fn get_pass(repo: &ClientRepository, id: &str) -> Result<Option<Value>, String> {
    let Some(row) = load_pass_row(repo, id).await? else {
        return Ok(None);
    };
    let dest = get_destination(repo, &row[3].s()).await?;
    Ok(Some(pass_from_row(&row, dest.as_ref(), Utc::now())))
}

pub async fn list_passes(
    repo: &ClientRepository,
    status: Option<&str>,
    destination_id: Option<&str>,
    history: bool,
) -> Result<Vec<Value>, String> {
    let rows = q(repo, "SELECT id, pass_code, student_name, destination_id, origin_room, template_id, status, issued_at, arrived_at, returned_at, cancelled_at, expected_return_at, override_capacity, writer_transport, issued_by, closed_by FROM hall_pass_passes ORDER BY issued_at DESC LIMIT 500", &[]).await?;
    let dests = list_destinations(repo).await?;
    let now = Utc::now();
    let mut out = Vec::new();
    for row in rows {
        let dest = dests.iter().find(|d| d["id"] == json!(row[3].s()));
        let pass = pass_from_row(&row, dest, now);
        let st = pass["status"].as_str().unwrap_or("");
        if history {
            if is_active_status(st) && !pass["overdue"].as_bool().unwrap_or(false) {
                continue;
            }
            if !matches!(st, STATUS_RETURNED | STATUS_CANCELLED | STATUS_EXPIRED) && !pass["overdue"].as_bool().unwrap_or(false) {
                continue;
            }
        } else if !is_active_status(st) {
            continue;
        }
        if let Some(want) = status.filter(|s| !s.is_empty()) {
            if pass["display_status"] != json!(want) && pass["status"] != json!(want) {
                continue;
            }
        }
        if let Some(want) = destination_id.filter(|s| !s.is_empty()) {
            if pass["destination_id"] != json!(want) {
                continue;
            }
        }
        out.push(pass);
    }
    Ok(out)
}

pub async fn issue_pass(
    repo: &ClientRepository,
    body: &Value,
    actor: Option<&str>,
) -> Result<Value, (u16, Value)> {
    let student = sanitize_display_name(
        body.get("student_name")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if student.is_empty() {
        return Err((400, json!({"error": "Student name is required"})));
    }
    let dest_id = body
        .get("destination_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let dest = get_destination(repo, dest_id)
        .await
        .map_err(|e| (500, json!({"error": e})))?
        .ok_or_else(|| (404, json!({"error": "Destination not found"})))?;
    if dest["enabled"] != json!(true) {
        return Err((409, json!({"error": "That destination is disabled"})));
    }
    let active = dest["active_count"].as_i64().unwrap_or(0);
    let cap = dest["capacity"].as_i64().unwrap_or(1);
    let override_capacity = body
        .get("override_capacity")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if capacity_full(active, cap) && !override_capacity {
        return Err((
            409,
            json!({
                "error": "Destination is full. Wait or ask staff to override.",
                "full": true,
                "wait": true,
                "active_count": active,
                "capacity": cap,
                "destination_id": dest_id,
            }),
        ));
    }
    let origin = body
        .get("origin_room")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(40)
        .collect::<String>();
    let template_id = match body
        .get("template_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => default_template(repo)
            .await
            .map_err(|e| (500, json!({"error": e})))?["id"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    };
    let issued = Utc::now();
    let expected_minutes = dest["expected_minutes"].as_i64().unwrap_or(10);
    let expected = expected_return_at(issued, expected_minutes);
    let id = Uuid::new_v4().to_string();
    let pass_code = format!("HP-{}", &id.replace('-', "")[..6].to_ascii_uppercase());
    let transport = body
        .get("writer_transport")
        .and_then(Value::as_str)
        .unwrap_or(writer::ACTIVE_TRANSPORT);
    writer::queue_write(transport, &id, false).map_err(|e| (409, json!({"error": e})))?;
    x(
        repo,
        "INSERT INTO hall_pass_passes (id, pass_code, student_name, destination_id, origin_room, template_id, status, issued_at, arrived_at, returned_at, cancelled_at, expected_return_at, override_capacity, writer_transport, issued_by, closed_by, notes) VALUES (?1,?2,?3,?4,?5,?6,'issued',?7,NULL,NULL,NULL,?8,?9,?10,?11,NULL,NULL)",
        &[
            DVal::t(&id), DVal::t(&pass_code), DVal::t(&student), DVal::t(dest_id), DVal::t(&origin), DVal::t(&template_id),
            DVal::t(issued.to_rfc3339()), DVal::t(expected.to_rfc3339()), DVal::i(override_capacity as i64), DVal::t(writer::ACTIVE_TRANSPORT), DVal::ot(actor),
        ],
    )
    .await
    .map_err(|e| (500, json!({"error": e})))?;
    let pass = get_pass(repo, &id)
        .await
        .map_err(|e| (500, json!({"error": e})))?
        .ok_or((500, json!({"error": "Pass was not saved"})))?;
    Ok(json!({
        "pass": pass,
        "full": false,
        "wait": false,
        "override_capacity": override_capacity,
        "writer": writer::queue_write(writer::ACTIVE_TRANSPORT, &id, false).unwrap_or(json!({})),
    }))
}

pub async fn mark_arrived(repo: &ClientRepository, id: &str) -> Result<Value, (u16, String)> {
    let pass = get_pass(repo, id)
        .await
        .map_err(|e| (500, e))?
        .ok_or((404, "Pass not found".into()))?;
    if !is_active_status(pass["status"].as_str().unwrap_or("")) {
        return Err((409, "Only an active pass can be marked arrived".into()));
    }
    if pass["has_kiosk"] != json!(true) {
        return Err((
            409,
            "This destination has no kiosk; use classroom return instead".into(),
        ));
    }
    x(
        repo,
        "UPDATE hall_pass_passes SET status='at_destination', arrived_at=?2 WHERE id=?1",
        &[DVal::t(id), DVal::t(now())],
    )
    .await
    .map_err(|e| (500, e))?;
    get_pass(repo, id)
        .await
        .map_err(|e| (500, e))?
        .ok_or((404, "Pass not found".into()))
}

pub async fn mark_returned(
    repo: &ClientRepository,
    id: &str,
    actor: Option<&str>,
) -> Result<Value, (u16, String)> {
    let pass = get_pass(repo, id)
        .await
        .map_err(|e| (500, e))?
        .ok_or((404, "Pass not found".into()))?;
    if !is_active_status(pass["status"].as_str().unwrap_or("")) {
        return Err((409, "Only an active pass can be returned".into()));
    }
    writer::queue_write(writer::ACTIVE_TRANSPORT, id, true).map_err(|e| (409, e))?;
    x(
        repo,
        "UPDATE hall_pass_passes SET status='returned', returned_at=?2, closed_by=?3 WHERE id=?1",
        &[DVal::t(id), DVal::t(now()), DVal::ot(actor)],
    )
    .await
    .map_err(|e| (500, e))?;
    get_pass(repo, id)
        .await
        .map_err(|e| (500, e))?
        .ok_or((404, "Pass not found".into()))
}

pub async fn mark_cancelled(
    repo: &ClientRepository,
    id: &str,
    actor: Option<&str>,
) -> Result<Value, (u16, String)> {
    let pass = get_pass(repo, id)
        .await
        .map_err(|e| (500, e))?
        .ok_or((404, "Pass not found".into()))?;
    if !is_active_status(pass["status"].as_str().unwrap_or("")) {
        return Err((409, "Only an active pass can be cancelled".into()));
    }
    writer::queue_write(writer::ACTIVE_TRANSPORT, id, true).map_err(|e| (409, e))?;
    x(
        repo,
        "UPDATE hall_pass_passes SET status='cancelled', cancelled_at=?2, closed_by=?3 WHERE id=?1",
        &[DVal::t(id), DVal::t(now()), DVal::ot(actor)],
    )
    .await
    .map_err(|e| (500, e))?;
    get_pass(repo, id)
        .await
        .map_err(|e| (500, e))?
        .ok_or((404, "Pass not found".into()))
}

pub async fn render_for_pass(
    repo: &ClientRepository,
    id: &str,
    idle: bool,
) -> Result<render::RenderedPass, String> {
    let pass = get_pass(repo, id).await?.ok_or("Pass not found")?;
    let template = match pass["template_id"].as_str() {
        Some(tid) if !tid.is_empty() => get_template(repo, tid)
            .await?
            .unwrap_or(default_template(repo).await?),
        _ => default_template(repo).await?,
    };
    let dest_id = pass["destination_id"].as_str().unwrap_or("");
    let widgets = if idle {
        template["idle_widgets"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    } else {
        template["widgets"].as_array().cloned().unwrap_or_default()
    };
    let spec = render::RenderSpec {
        width: template["width"].as_u64().unwrap_or(400) as u32,
        height: template["height"].as_u64().unwrap_or(300) as u32,
        color_mode: template["color_mode"].as_str().unwrap_or("bw").to_string(),
        dither: template["dither"].as_bool().unwrap_or(false),
        identifier_mode: template["identifier_mode"]
            .as_str()
            .unwrap_or(IDENTIFIER_FIRST_LAST_INITIAL)
            .to_string(),
        show_qr: template["show_qr"].as_bool().unwrap_or(true),
        widgets,
    };
    let fields = render::PassFields {
        student_name: pass["student_name"].as_str().unwrap_or("").to_string(),
        destination: pass["destination_name"].as_str().unwrap_or("").to_string(),
        origin_room: pass["origin_room"].as_str().unwrap_or("").to_string(),
        departed: short_time(pass["issued_at"].as_str().unwrap_or("")),
        return_by: short_time(pass["expected_return_at"].as_str().unwrap_or("")),
        pass_id: pass["pass_code"].as_str().unwrap_or("").to_string(),
        idle,
        route_map: if idle { None } else { load_map(dest_id) },
    };
    render::render_pass(&spec, &fields)
}

fn short_time(rfc: &str) -> String {
    parse_rfc3339(rfc)
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_else(|| rfc.to_string())
}

pub fn history_csv(passes: &[Value]) -> String {
    let mut out = String::from("pass_code,student_name,destination,origin_room,status,issued_at,returned_at,cancelled_at,overdue\n");
    for p in passes {
        let cols = [
            p["pass_code"].as_str().unwrap_or(""),
            p["student_name"].as_str().unwrap_or(""),
            p["destination_name"].as_str().unwrap_or(""),
            p["origin_room"].as_str().unwrap_or(""),
            p["display_status"].as_str().unwrap_or(""),
            p["issued_at"].as_str().unwrap_or(""),
            p["returned_at"].as_str().unwrap_or(""),
            p["cancelled_at"].as_str().unwrap_or(""),
            if p["overdue"].as_bool().unwrap_or(false) {
                "yes"
            } else {
                "no"
            },
        ];
        out.push_str(
            &cols
                .iter()
                .map(|c| csv_escape(c))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');
    }
    out
}

fn csv_escape(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

pub async fn library_items(repo: &ClientRepository) -> Vec<Value> {
    if !addon_active() {
        return Vec::new();
    }
    list_templates(repo)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|t| json!({"type":"hall_pass","id": t["id"], "name": t["name"], "subtype": t["preset"], "updated_at": t["updated_at"]}))
        .collect()
}

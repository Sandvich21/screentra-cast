use super::catalog::{self, BuiltinSize};
use crate::api::ClientRepository;
use crate::interactive_data::{q, x, DVal};
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use uuid::Uuid;

pub fn now() -> String {
    Utc::now().to_rfc3339()
}

pub async fn ensure_ready(repo: &ClientRepository) -> Result<(), String> {
    seed_catalog(repo).await?;
    let rows = q(repo, "SELECT id FROM print_settings WHERE id = 1", &[]).await?;
    if rows.is_empty() {
        x(repo, "INSERT INTO print_settings (id, image_retain_hours, history_retain_days, mismatch_hold, job_ttl_seconds, updated_at) VALUES (1, 0, 30, 1, 120, ?1) ON CONFLICT (id) DO NOTHING", &[DVal::t(now())]).await?;
    }
    Ok(())
}

async fn seed_catalog(repo: &ClientRepository) -> Result<(), String> {
    let stamp = now();
    for size in catalog::BUILTIN_SIZES {
        upsert_builtin(repo, size, &stamp).await?;
    }
    Ok(())
}

async fn upsert_builtin(repo: &ClientRepository, size: &BuiltinSize, stamp: &str) -> Result<(), String> {
    x(
        repo,
        "INSERT INTO label_sizes (id, name, dk_code, kind, width_mm, length_mm, default_length_mm, dots_total_w, dots_total_l, printable_w, printable_l, margin_top, margin_bottom, margin_left, margin_right, color, builtin, verified, notes, archived_at, created_by, created_at, updated_at, page_size, page_width_mm, page_length_mm, sheet_rows, sheet_columns, pitch_x_mm, pitch_y_mm, page_margin_top_mm, page_margin_left_mm)
         VALUES (?1, ?2, ?3, ?4, CAST(?5 AS text)::double precision, CAST(?6 AS text)::double precision, CAST(?7 AS text)::double precision, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, true, (?17 = 'true'), ?18, NULL, 'system', ?19, ?19, ?20, CAST(?21 AS text)::double precision, CAST(?22 AS text)::double precision, ?23, ?24, CAST(?25 AS text)::double precision, CAST(?26 AS text)::double precision, CAST(?27 AS text)::double precision, CAST(?28 AS text)::double precision)
         ON CONFLICT (id) DO UPDATE SET name=EXCLUDED.name, dk_code=EXCLUDED.dk_code, kind=EXCLUDED.kind, width_mm=EXCLUDED.width_mm, length_mm=EXCLUDED.length_mm, default_length_mm=EXCLUDED.default_length_mm, dots_total_w=EXCLUDED.dots_total_w, dots_total_l=EXCLUDED.dots_total_l, printable_w=EXCLUDED.printable_w, printable_l=EXCLUDED.printable_l, margin_top=EXCLUDED.margin_top, margin_bottom=EXCLUDED.margin_bottom, margin_left=EXCLUDED.margin_left, margin_right=EXCLUDED.margin_right, color=EXCLUDED.color, builtin=true, verified=EXCLUDED.verified, notes=EXCLUDED.notes, updated_at=EXCLUDED.updated_at, page_size=EXCLUDED.page_size, page_width_mm=EXCLUDED.page_width_mm, page_length_mm=EXCLUDED.page_length_mm, sheet_rows=EXCLUDED.sheet_rows, sheet_columns=EXCLUDED.sheet_columns, pitch_x_mm=EXCLUDED.pitch_x_mm, pitch_y_mm=EXCLUDED.pitch_y_mm, page_margin_top_mm=EXCLUDED.page_margin_top_mm, page_margin_left_mm=EXCLUDED.page_margin_left_mm",
        &[
            DVal::t(size.id), DVal::t(size.name), DVal::ot(size.dk_code), DVal::t(size.kind),
            DVal::t(format!("{}", size.width_mm)), DVal::ot(size.length_mm.map(|v| format!("{v}")).as_deref()),
            DVal::ot(size.default_length_mm.map(|v| format!("{v}")).as_deref()),
            DVal::i(size.dots_total_w as i64), DVal::i(size.dots_total_l as i64),
            DVal::i(size.printable_w as i64), DVal::i(size.printable_l as i64),
            DVal::i(size.margin_top as i64), DVal::i(size.margin_bottom as i64),
            DVal::i(size.margin_left as i64), DVal::i(size.margin_right as i64),
            DVal::t(size.color), DVal::t(if size.verified { "true" } else { "false" }), DVal::ot(size.notes), DVal::t(stamp),
            DVal::ot(size.page_size),
            DVal::ot(size.page_width_mm.map(|v| format!("{v}")).as_deref()),
            DVal::ot(size.page_length_mm.map(|v| format!("{v}")).as_deref()),
            DVal::oi(size.sheet_rows.map(|v| v as i64)),
            DVal::oi(size.sheet_columns.map(|v| v as i64)),
            DVal::ot(size.pitch_x_mm.map(|v| format!("{v}")).as_deref()),
            DVal::ot(size.pitch_y_mm.map(|v| format!("{v}")).as_deref()),
            DVal::ot(size.page_margin_top_mm.map(|v| format!("{v}")).as_deref()),
            DVal::ot(size.page_margin_left_mm.map(|v| format!("{v}")).as_deref()),
        ],
    ).await?;
    Ok(())
}

fn size_from_row(r: &[DVal]) -> Value {
    json!({
        "id": r[0].s(),
        "name": r[1].s(),
        "dk_code": r[2].text(),
        "kind": r[3].s(),
        "width_mm": r[4].s().parse::<f64>().unwrap_or(0.0),
        "length_mm": r[5].text().and_then(|s| s.parse::<f64>().ok()),
        "default_length_mm": r[6].text().and_then(|s| s.parse::<f64>().ok()),
        "dots_total_w": r[7].int().unwrap_or(0),
        "dots_total_l": r[8].int().unwrap_or(0),
        "printable_w": r[9].int().unwrap_or(0),
        "printable_l": r[10].int().unwrap_or(0),
        "margin_top": r[11].int().unwrap_or(0),
        "margin_bottom": r[12].int().unwrap_or(0),
        "margin_left": r[13].int().unwrap_or(0),
        "margin_right": r[14].int().unwrap_or(0),
        "color": r[15].s(),
        "prints_color": crate::printing::catalog::prints_color(&r[15].s()),
        "builtin": truthy(&r[16]),
        "verified": truthy(&r[17]),
        "notes": r[18].text(),
        "archived_at": r[19].text(),
        "created_by": r[20].text(),
        "created_at": r[21].s(),
        "updated_at": r[22].s(),
        "page_size": r.get(23).and_then(|v| v.text()),
        "page_width_mm": r.get(24).and_then(|v| v.text()).and_then(|s| s.parse::<f64>().ok()),
        "page_length_mm": r.get(25).and_then(|v| v.text()).and_then(|s| s.parse::<f64>().ok()),
        "sheet_rows": r.get(26).and_then(|v| v.int()),
        "sheet_columns": r.get(27).and_then(|v| v.int()),
        "pitch_x_mm": r.get(28).and_then(|v| v.text()).and_then(|s| s.parse::<f64>().ok()),
        "pitch_y_mm": r.get(29).and_then(|v| v.text()).and_then(|s| s.parse::<f64>().ok()),
        "page_margin_top_mm": r.get(30).and_then(|v| v.text()).and_then(|s| s.parse::<f64>().ok()),
        "page_margin_left_mm": r.get(31).and_then(|v| v.text()).and_then(|s| s.parse::<f64>().ok()),
    })
}

const SIZE_COLS: &str = "id, name, dk_code, kind, width_mm::text, length_mm::text, default_length_mm::text, dots_total_w, dots_total_l, printable_w, printable_l, margin_top, margin_bottom, margin_left, margin_right, color, builtin::int, verified::int, notes, archived_at, created_by, created_at, updated_at, page_size, page_width_mm::text, page_length_mm::text, sheet_rows, sheet_columns, pitch_x_mm::text, pitch_y_mm::text, page_margin_top_mm::text, page_margin_left_mm::text";

pub fn truthy(v: &DVal) -> bool {
    matches!(v.int(), Some(n) if n != 0) || matches!(v.text().as_deref(), Some("t" | "true" | "1" | "TRUE"))
}

pub fn truthy_json(v: &Value) -> bool {
    v.as_bool().unwrap_or(false) || v.as_i64() == Some(1) || v.as_str() == Some("true")
}

pub async fn list_sizes(repo: &ClientRepository, include_archived: bool) -> Result<Vec<Value>, String> {
    ensure_ready(repo).await?;
    let sql = if include_archived {
        format!("SELECT {SIZE_COLS} FROM label_sizes ORDER BY builtin DESC, name")
    } else {
        format!("SELECT {SIZE_COLS} FROM label_sizes WHERE archived_at IS NULL ORDER BY builtin DESC, name")
    };
    Ok(q(repo, &sql, &[]).await?.iter().map(|r| size_from_row(r)).collect())
}

pub async fn get_size(repo: &ClientRepository, id: &str) -> Result<Option<Value>, String> {
    let rows = q(repo, &format!("SELECT {SIZE_COLS} FROM label_sizes WHERE id = ?1"), &[DVal::t(id)]).await?;
    Ok(rows.first().map(|r| size_from_row(r)))
}

pub async fn size_in_use(repo: &ClientRepository, id: &str) -> Result<bool, String> {
    let a = q(repo, "SELECT 1 FROM printers WHERE override_size_id = ?1 OR detected_size_id = ?1 LIMIT 1", &[DVal::t(id)]).await?;
    let b = q(repo, "SELECT 1 FROM label_templates WHERE size_id = ?1 LIMIT 1", &[DVal::t(id)]).await?;
    Ok(!a.is_empty() || !b.is_empty())
}

pub async fn settings(repo: &ClientRepository) -> Result<Value, String> {
    ensure_ready(repo).await?;
    let rows = q(repo, "SELECT image_retain_hours, history_retain_days, mismatch_hold::int, job_ttl_seconds, standard_job_ttl_seconds FROM print_settings WHERE id = 1", &[]).await?;
    let r = rows.first().ok_or("print settings missing")?;
    Ok(json!({
        "image_retain_hours": r[0].int().unwrap_or(0),
        "history_retain_days": r[1].int().unwrap_or(30),
        "mismatch_hold": truthy(&r[2]),
        "job_ttl_seconds": r[3].int().unwrap_or(120),
        "standard_job_ttl_seconds": r.get(4).and_then(|v| v.int()).unwrap_or(600),
    }))
}

pub fn job_dir() -> std::path::PathBuf {
    crate::storage::default_storage()
        .contained_category_dir("print-jobs")
        .unwrap_or_else(|_| crate::storage::media_uploads_dir().join("print-jobs"))
}

fn print_job_stored_name(path: &str) -> Result<String, String> {
    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "read print png: invalid raster path".to_string())?;
    if name.is_empty() || !(name.ends_with(".png") || name.ends_with(".pdf")) {
        return Err("read print document: invalid path".to_string());
    }
    Ok(name.to_string())
}

pub fn write_png(job_id: &str, png: &[u8]) -> Result<String, String> {
    write_document(job_id, png, "png")
}

pub fn write_pdf(job_id: &str, pdf: &[u8]) -> Result<String, String> {
    write_document(job_id, pdf, "pdf")
}

fn write_document(job_id: &str, bytes: &[u8], ext: &str) -> Result<String, String> {
    crate::storage::default_storage()
        .ensure_category("print-jobs")
        .map_err(|e| format!("print job dir: {e}"))?;
    let _ = job_dir();
    let stored_name = format!("{job_id}.{ext}");
    crate::storage::default_storage()
        .put("print-jobs", &stored_name, bytes)
        .map_err(|e| format!("write print document: {e}"))?;
    Ok(format!("./uploads/print-jobs/{job_id}.{ext}"))
}

pub fn read_png(path: &str) -> Result<Vec<u8>, String> {
    let stored_name = print_job_stored_name(path)?;
    crate::storage::default_storage()
        .open("print-jobs", &stored_name, None)
        .map(|opened| opened.bytes)
        .map_err(|e| format!("read print png: {e}"))
}

pub fn delete_png(path: &str) {
    // PNG and PDF job files share this path. Retention deletes both.
    if let Ok(stored_name) = print_job_stored_name(path) {
        let _ = crate::storage::default_storage().delete("print-jobs", &stored_name);
    }
}

pub async fn cleanup(repo: &ClientRepository) -> Result<(u64, u64), String> {
    ensure_ready(repo).await?;
    let cfg = settings(repo).await?;
    let image_hours = cfg["image_retain_hours"].as_i64().unwrap_or(0).clamp(0, 24);
    let history_days = cfg["history_retain_days"].as_i64().unwrap_or(30).max(1);
    let stamp = Utc::now();
    let expire_before = stamp.to_rfc3339();
    let stale = q(repo, "SELECT id, raster_path FROM print_jobs WHERE status IN ('queued','sent','printing') AND expires_at < ?1", &[DVal::t(&expire_before)]).await?;
    for row in &stale {
        if let Some(path) = row[1].text() { delete_png(&path); }
        x(repo, "UPDATE print_jobs SET status='expired', error_code='expired', error_text='Print job expired before it finished', raster_path=NULL, finished_at=?2 WHERE id=?1", &[DVal::t(row[0].s()), DVal::t(now())]).await?;
        let _ = stamp;
    }
    let image_cutoff = (stamp - Duration::hours(image_hours)).to_rfc3339();
    let finished = q(repo, "SELECT id, raster_path FROM print_jobs WHERE raster_path IS NOT NULL AND finished_at IS NOT NULL AND finished_at <= ?1", &[DVal::t(&image_cutoff)]).await?;
    let mut images = 0u64;
    for row in &finished {
        if let Some(path) = row[1].text() { delete_png(&path); }
        x(repo, "UPDATE print_jobs SET raster_path=NULL WHERE id=?1", &[DVal::t(row[0].s())]).await?;
        images += 1;
    }
    let history_cutoff = (stamp - Duration::days(history_days)).to_rfc3339();
    let old = q(repo, "SELECT id, raster_path FROM print_jobs WHERE created_at < ?1", &[DVal::t(&history_cutoff)]).await?;
    let mut history = 0u64;
    for row in &old {
        if let Some(path) = row[1].text() { delete_png(&path); }
        x(repo, "DELETE FROM print_jobs WHERE id=?1", &[DVal::t(row[0].s())]).await?;
        history += 1;
    }
    Ok((images, history))
}

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalog_seeds_dk1201_and_flags_unverified_sizes() {
        let repo = crate::test_db::repo().await;
        ensure_ready(&repo).await.expect("seed");
        let sizes = list_sizes(&repo, true).await.expect("list");
        let dk = sizes.iter().find(|s| s["id"] == "dk-1201").expect("dk-1201");
        assert_eq!(dk["printable_w"], 306);
        assert_eq!(dk["printable_l"], 991);
        assert_eq!(dk["verified"], true);
        let small = sizes.iter().find(|s| s["id"] == "dk-1209").expect("dk-1209");
        assert_eq!(small["verified"], false);
        let letter = sizes.iter().find(|s| s["id"] == "page-letter").expect("page-letter");
        assert_eq!(letter["kind"], "page");
        assert_eq!(letter["page_size"], "letter");
        let sheet = sizes.iter().find(|s| s["id"] == "avery-5160").expect("avery-5160");
        assert_eq!(sheet["kind"], "sheet");
        assert_eq!(sheet["sheet_columns"], 3);
        assert_eq!(sheet["sheet_rows"], 10);
        let a4_sheet = sizes.iter().find(|s| s["id"] == "avery-l7160").expect("avery-l7160");
        assert_eq!(a4_sheet["page_size"], "a4");
        let dk = sizes.iter().find(|s| s["id"] == "dk-1201").expect("dk-1201");
        assert!(dk["page_size"].is_null());
        assert_eq!(dk["printable_w"], 306);
    }

    #[test]
    fn legacy_raster_path_resolves_from_data_dir_print_jobs() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap();
        let data_dir = std::env::temp_dir().join(format!(
            "screentra-print-raster-{}",
            uuid::Uuid::new_v4()
        ));
        let raster_dir = data_dir.join("uploads/print-jobs");
        std::fs::create_dir_all(&raster_dir).unwrap();
        std::fs::write(raster_dir.join("job-legacy.png"), b"png-bytes").unwrap();
        let old = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe {
            std::env::set_var("SIGNAGE_DATA_DIR", &data_dir);
        }
        let from_legacy = read_png("./uploads/print-jobs/job-legacy.png");
        let from_relative = read_png("uploads/print-jobs/job-legacy.png");
        let stored = write_png("job-new", b"new-bytes").expect("write");
        let from_new = read_png(&stored);
        unsafe {
            match old {
                Some(value) => std::env::set_var("SIGNAGE_DATA_DIR", value),
                None => std::env::remove_var("SIGNAGE_DATA_DIR"),
            }
        }
        assert_eq!(from_legacy.unwrap(), b"png-bytes");
        assert_eq!(from_relative.unwrap(), b"png-bytes");
        assert_eq!(stored, "./uploads/print-jobs/job-new.png");
        assert_eq!(from_new.unwrap(), b"new-bytes");
        assert!(data_dir.join("uploads/print-jobs/job-new.png").is_file());
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn cleanup_deletes_finished_standard_job_pdfs() {
        let _guard = crate::PROCESS_ENV_TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let data_dir = std::env::temp_dir().join(format!("screentra-print-pdf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(data_dir.join("uploads")).unwrap();
        let old = std::env::var_os("SIGNAGE_DATA_DIR");
        unsafe { std::env::set_var("SIGNAGE_DATA_DIR", &data_dir); }
        let repo = crate::test_db::repo().await;
        ensure_ready(&repo).await.expect("seed");
        let stored = write_pdf("job-office-pdf", b"%PDF-1.4 office").expect("write pdf");
        let stamp = now();
        x(&repo, "INSERT INTO print_jobs (id, trigger, copies, status, raster_path, created_at, expires_at, finished_at, document_kind) VALUES ('job-office-pdf','test',1,'printed',?1,?2,?2,?2,'pdf')", &[DVal::t(&stored), DVal::t(&stamp)]).await.expect("insert job");
        let (images, _) = cleanup(&repo).await.expect("cleanup");
        unsafe {
            match old {
                Some(value) => std::env::set_var("SIGNAGE_DATA_DIR", value),
                None => std::env::remove_var("SIGNAGE_DATA_DIR"),
            }
        }
        assert!(images >= 1, "finished PDF should be removed");
        assert!(read_png(&stored).is_err(), "PDF file should be gone");
        let rows = q(&repo, "SELECT raster_path FROM print_jobs WHERE id='job-office-pdf'", &[]).await.unwrap();
        assert!(rows[0][0].text().is_none(), "job path cleared");
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}

//! Hall-pass admin routes (`/api/hall-pass/*`). Status is readable while the
//! add-on is off so the dashboard can hide itself; every other route is 404
//! until `screentra.hall-pass` is enabled.

use super::store;
use super::*;
use crate::interactive_data::Principal;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, FromRef, Multipart, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_MAP_BYTES: usize = 2 * 1024 * 1024;

fn err(status: u16, msg: impl Into<String>) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
        Json(json!({"error": msg.into()})),
    )
        .into_response()
}

fn need_active() -> Result<(), Response> {
    if addon_active() {
        Ok(())
    } else {
        Err(err(404, "Not found"))
    }
}

async fn ready(repo: &crate::api::ClientRepository) -> Result<(), Response> {
    need_active()?;
    store::ensure_ready(repo).await.map_err(|e| err(500, e))
}

async fn status_handler() -> Response {
    Json(json!({
        "addon_id": ADDON_ID,
        "addon_active": addon_active(),
        "presets": display_presets().iter().map(|p| json!({"id": p.id, "label": p.label, "width": p.width, "height": p.height, "color_mode": p.color_mode})).collect::<Vec<_>>(),
        "identifier_modes": identifier_modes(),
        "writer": writer::status(),
        "scope_note": "Non-emergency hallway traffic only. Emergencies use phones, radios, cell phones, and the classroom two-way PA system.",
    }))
    .into_response()
}

async fn destinations_handler(State(repo): State<crate::api::ClientRepository>) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::list_destinations(&repo).await {
        Ok(destinations) => Json(json!({"destinations": destinations})).into_response(),
        Err(e) => err(500, e),
    }
}

async fn create_destination(
    State(repo): State<crate::api::ClientRepository>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::upsert_destination(&repo, None, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(400, e),
    }
}

async fn update_destination(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::upsert_destination(&repo, Some(&id), &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(400, e),
    }
}

async fn delete_destination(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::delete_destination(&repo, &id).await {
        Ok(()) => Json(json!({"deleted": true})).into_response(),
        Err(e) => err(409, e),
    }
}

async fn upload_map(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    let mut bytes = None;
    while let Ok(Some(field)) = multipart.next_field().await {
        if field.name() == Some("file") || field.name() == Some("map") {
            match field.bytes().await {
                Ok(b) => bytes = Some(b.to_vec()),
                Err(e) => return err(400, e.to_string()),
            }
        }
    }
    let Some(raw) = bytes else {
        return err(400, "Upload a PNG route map as file");
    };
    let png = match render::quantize_map_png(&raw) {
        Ok(p) => p,
        Err(e) => return err(400, e),
    };
    match store::save_map(&repo, &id, &png).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(400, e),
    }
}

async fn get_map(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::load_map(&id) {
        Some(bytes) => png_response(bytes, "route-map.png"),
        None => err(404, "No route map"),
    }
}

async fn templates_handler(State(repo): State<crate::api::ClientRepository>) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::list_templates(&repo).await {
        Ok(templates) => Json(json!({"templates": templates})).into_response(),
        Err(e) => err(500, e),
    }
}

async fn create_template(
    State(repo): State<crate::api::ClientRepository>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::save_template(&repo, None, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(400, e),
    }
}

async fn get_template(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::get_template(&repo, &id).await {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => err(404, "Template not found"),
        Err(e) => err(500, e),
    }
}

async fn update_template(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::save_template(&repo, Some(&id), &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(400, e),
    }
}

async fn delete_template(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::delete_template(&repo, &id).await {
        Ok(()) => Json(json!({"deleted": true})).into_response(),
        Err(e) => err(500, e),
    }
}

#[derive(Deserialize)]
struct PassQuery {
    status: Option<String>,
    destination_id: Option<String>,
    history: Option<String>,
}

async fn list_passes(
    State(repo): State<crate::api::ClientRepository>,
    Query(q): Query<PassQuery>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    let history = matches!(q.history.as_deref(), Some("1" | "true" | "yes"));
    match store::list_passes(
        &repo,
        q.status.as_deref(),
        q.destination_id.as_deref(),
        history,
    )
    .await
    {
        Ok(passes) => Json(json!({"passes": passes})).into_response(),
        Err(e) => err(500, e),
    }
}

async fn issue_handler(
    State(repo): State<crate::api::ClientRepository>,
    axum::Extension(principal): Principal,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::issue_pass(&repo, &body, Some(&principal.username)).await {
        Ok(v) => Json(v).into_response(),
        Err((status, v)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            Json(v),
        )
            .into_response(),
    }
}

async fn get_pass(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::get_pass(&repo, &id).await {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => err(404, "Pass not found"),
        Err(e) => err(500, e),
    }
}

async fn arrive_handler(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::mark_arrived(&repo, &id).await {
        Ok(v) => Json(v).into_response(),
        Err((s, m)) => err(s, m),
    }
}

async fn return_handler(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
    axum::Extension(principal): Principal,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::mark_returned(&repo, &id, Some(&principal.username)).await {
        Ok(v) => Json(json!({"pass": v, "idle": true, "writer": writer::status()})).into_response(),
        Err((s, m)) => err(s, m),
    }
}

async fn cancel_handler(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
    axum::Extension(principal): Principal,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::mark_cancelled(&repo, &id, Some(&principal.username)).await {
        Ok(v) => Json(v).into_response(),
        Err((s, m)) => err(s, m),
    }
}

async fn pass_png(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    image_handler(repo, id, false, false).await
}

async fn pass_bin(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    image_handler(repo, id, false, true).await
}

async fn idle_png(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    image_handler(repo, id, true, false).await
}

async fn idle_bin(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    image_handler(repo, id, true, true).await
}

async fn image_handler(
    repo: crate::api::ClientRepository,
    id: String,
    idle: bool,
    packed: bool,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::render_for_pass(&repo, &id, idle).await {
        Ok(rendered) => {
            if packed {
                match rendered.packed {
                    Some(buf) => {
                        let _ = (
                            rendered.width,
                            rendered.height,
                            rendered.color_mode.as_str(),
                        );
                        (
                            [
                                (header::CONTENT_TYPE, "application/octet-stream"),
                                (
                                    header::CONTENT_DISPOSITION,
                                    "attachment; filename=\"hall-pass.bin\"",
                                ),
                            ],
                            buf,
                        )
                            .into_response()
                    }
                    None => err(
                        400,
                        "Packed 1 bpp output is only available for monochrome presets",
                    ),
                }
            } else {
                png_response(
                    rendered.png,
                    if idle {
                        "hall-pass-idle.png"
                    } else {
                        "hall-pass.png"
                    },
                )
            }
        }
        Err(e) => err(404, e),
    }
}

async fn preview_handler(
    State(repo): State<crate::api::ClientRepository>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    let idle = body.get("idle").and_then(Value::as_bool).unwrap_or(false);
    let template = if let Some(id) = body.get("template_id").and_then(Value::as_str) {
        store::get_template(&repo, id).await.ok().flatten()
    } else {
        None
    };
    let template = match template {
        Some(t) => t,
        None => match store::default_template(&repo).await {
            Ok(t) => t,
            Err(e) => return err(500, e),
        },
    };
    let widgets = if idle {
        body.get("idle_widgets")
            .cloned()
            .or_else(|| template.get("idle_widgets").cloned())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    } else {
        body.get("widgets")
            .cloned()
            .or_else(|| template.get("widgets").cloned())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
    };
    let spec = render::RenderSpec {
        width: body
            .get("width")
            .and_then(Value::as_u64)
            .or_else(|| template["width"].as_u64())
            .unwrap_or(400) as u32,
        height: body
            .get("height")
            .and_then(Value::as_u64)
            .or_else(|| template["height"].as_u64())
            .unwrap_or(300) as u32,
        color_mode: body
            .get("color_mode")
            .and_then(Value::as_str)
            .or_else(|| template["color_mode"].as_str())
            .unwrap_or("bw")
            .to_string(),
        dither: body
            .get("dither")
            .and_then(Value::as_bool)
            .or_else(|| template["dither"].as_bool())
            .unwrap_or(false),
        identifier_mode: body
            .get("identifier_mode")
            .and_then(Value::as_str)
            .or_else(|| template["identifier_mode"].as_str())
            .unwrap_or(IDENTIFIER_FIRST_LAST_INITIAL)
            .to_string(),
        show_qr: body
            .get("show_qr")
            .and_then(Value::as_bool)
            .or_else(|| template["show_qr"].as_bool())
            .unwrap_or(true),
        widgets,
    };
    let dest_id = body
        .get("destination_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let fields = render::PassFields {
        student_name: body
            .get("student_name")
            .and_then(Value::as_str)
            .unwrap_or("Jordan Miller")
            .to_string(),
        destination: body
            .get("destination")
            .and_then(Value::as_str)
            .unwrap_or("Nurse")
            .to_string(),
        origin_room: body
            .get("origin_room")
            .and_then(Value::as_str)
            .unwrap_or("204")
            .to_string(),
        departed: body
            .get("departed")
            .and_then(Value::as_str)
            .unwrap_or("09:15")
            .to_string(),
        return_by: body
            .get("return_by")
            .and_then(Value::as_str)
            .unwrap_or("09:30")
            .to_string(),
        pass_id: body
            .get("pass_id")
            .and_then(Value::as_str)
            .unwrap_or("HP-TEST")
            .to_string(),
        idle,
        route_map: if idle { None } else { store::load_map(dest_id) },
    };
    match render::render_pass(&spec, &fields) {
        Ok(rendered) => png_response(rendered.png, "hall-pass-preview.png"),
        Err(e) => err(400, e),
    }
}

async fn history_csv(
    State(repo): State<crate::api::ClientRepository>,
    Query(q): Query<PassQuery>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::list_passes(
        &repo,
        q.status.as_deref(),
        q.destination_id.as_deref(),
        true,
    )
    .await
    {
        Ok(passes) => (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"hall-pass-history.csv\"",
                ),
            ],
            store::history_csv(&passes),
        )
            .into_response(),
        Err(e) => err(500, e),
    }
}

async fn writer_handler() -> Response {
    if let Err(r) = need_active() {
        return r;
    }
    Json(writer::status()).into_response()
}

fn png_response(bytes: Vec<u8>, filename: &str) -> Response {
    let mut res = Bytes::from(bytes).into_response();
    res.headers_mut()
        .insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
    if let Ok(value) = format!("inline; filename=\"{filename}\"").parse() {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, value);
    }
    res
}

pub(crate) fn router<S>() -> Router<S>
where
    crate::api::ClientRepository: FromRef<S>,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/hall-pass/status", get(status_handler))
        .route("/api/hall-pass/writer", get(writer_handler))
        .route(
            "/api/hall-pass/destinations",
            get(destinations_handler).post(create_destination),
        )
        .route(
            "/api/hall-pass/destinations/{id}",
            get(destination_one)
                .put(update_destination)
                .delete(delete_destination),
        )
        .route(
            "/api/hall-pass/destinations/{id}/map",
            get(get_map)
                .post(upload_map)
                .layer(DefaultBodyLimit::max(MAX_MAP_BYTES)),
        )
        .route(
            "/api/hall-pass/templates",
            get(templates_handler).post(create_template),
        )
        .route(
            "/api/hall-pass/templates/{id}",
            get(get_template)
                .put(update_template)
                .delete(delete_template),
        )
        .route(
            "/api/hall-pass/passes",
            get(list_passes).post(issue_handler),
        )
        .route("/api/hall-pass/passes/{id}", get(get_pass))
        .route("/api/hall-pass/passes/{id}/arrive", post(arrive_handler))
        .route("/api/hall-pass/passes/{id}/return", post(return_handler))
        .route("/api/hall-pass/passes/{id}/cancel", post(cancel_handler))
        .route("/api/hall-pass/passes/{id}/image.png", get(pass_png))
        .route("/api/hall-pass/passes/{id}/image.bin", get(pass_bin))
        .route("/api/hall-pass/passes/{id}/idle.png", get(idle_png))
        .route("/api/hall-pass/passes/{id}/idle.bin", get(idle_bin))
        .route("/api/hall-pass/preview", post(preview_handler))
        .route("/api/hall-pass/history.csv", get(history_csv))
}

async fn destination_one(
    State(repo): State<crate::api::ClientRepository>,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = ready(&repo).await {
        return r;
    }
    match store::get_destination(&repo, &id).await {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => err(404, "Destination not found"),
        Err(e) => err(500, e),
    }
}

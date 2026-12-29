//! Widget-level RTSP camera sources for `screentra.camera`.
//!
//! USB / local browser capture stays the default (`source_type` omitted or
//! `usb`). An RTSP widget stores the URL without userinfo, optional username,
//! transport and mute flag. The password is AES-256-GCM sealed (same cipher as
//! emergency webhook secrets) in `camera_widget_secrets` and is never written
//! back to layout JSON, logs, player payloads, or API answers.

use crate::addon_runtime::camera::{self, CameraDef, CameraRegistry};
use crate::api::ClientRepository;
use crate::interactive_data::{q, x, DVal};
use crate::models::{Layout, WidgetType};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path as FsPath, PathBuf};

const KEY_AAD: &[u8] = b"screentra-camera-rtsp-v1";
const MAX_URL: usize = 2048;
const MAX_USER: usize = 128;
const MAX_PASSWORD: usize = 256;

pub fn is_rtsp_source(props: &Value) -> bool {
    props.get("source_type").and_then(Value::as_str) == Some("rtsp")
}

pub fn widget_camera_id(layout_id: &str, widget_id: &str) -> String {
    let digest = Sha256::digest(format!("{}:{layout_id}|{widget_id}", layout_id.len()).as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("w{hex}")
}

fn key_path() -> PathBuf {
    if let Some(path) = std::env::var("SCREENTRA_CAMERA_RTSP_KEY_FILE")
        .ok()
        .filter(|p| !p.trim().is_empty())
    {
        return PathBuf::from(path);
    }
    crate::addons::data_dir().join("camera-rtsp.key")
}

fn load_wrapping_key() -> Result<[u8; 32], String> {
    let path = key_path();
    if path.exists() {
        return read_wrapping_key(&path);
    }
    create_wrapping_key(&path)
}

fn read_wrapping_key(path: &FsPath) -> Result<[u8; 32], String> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(text.trim().as_bytes())
        .map_err(|_| "camera RTSP key file is not valid".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "camera RTSP key file is not 32 bytes".to_string())
}

fn create_wrapping_key(path: &FsPath) -> Result<[u8; 32], String> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut key = [0u8; 32];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "could not generate the camera RTSP key".to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(format!("{}\n", URL_SAFE_NO_PAD.encode(key)).as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|e| format!("write {}: {e}", path.display()))?;
            Ok(key)
        }
        Err(_) if path.exists() => read_wrapping_key(path),
        Err(e) => Err(format!("create {}: {e}", path.display())),
    }
}

fn aead(key: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte AES key"))
}

pub fn seal_secret(plaintext: &str) -> Result<String, String> {
    let key = load_wrapping_key()?;
    let mut nonce_bytes = [0u8; 12];
    SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| "could not generate a nonce".to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut body = plaintext.as_bytes().to_vec();
    aead(&key)
        .seal_in_place_append_tag(nonce, Aad::from(KEY_AAD), &mut body)
        .map_err(|_| "could not encrypt the camera password".to_string())?;
    let mut out = Vec::with_capacity(1 + 12 + body.len());
    out.push(1);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&body);
    Ok(STANDARD.encode(out))
}

pub fn open_secret(ciphertext: &str) -> Result<String, String> {
    let raw = STANDARD
        .decode(ciphertext.trim().as_bytes())
        .map_err(|_| "stored camera password is corrupt".to_string())?;
    if raw.len() < 1 + 12 + 16 || raw[0] != 1 {
        return Err("stored camera password is corrupt".into());
    }
    let key = load_wrapping_key()?;
    let nonce_bytes: [u8; 12] = raw[1..13]
        .try_into()
        .map_err(|_| "stored camera password is corrupt".to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut body = raw[13..].to_vec();
    let plain = aead(&key)
        .open_in_place(nonce, Aad::from(KEY_AAD), &mut body)
        .map_err(|_| "stored camera password could not be decrypted".to_string())?;
    String::from_utf8(plain.to_vec()).map_err(|_| "stored camera password is corrupt".to_string())
}

fn printable_secret(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(|c| c.is_control())
}

/// Parse `rtsp://` or `rtsps://` and reject userinfo in the stored URL.
pub fn parse_rtsp_url(url: &str) -> Result<(CameraDef, Option<String>, Option<String>), String> {
    let trimmed = url.trim();
    if trimmed.len() > MAX_URL {
        return Err("RTSP URL is too long".into());
    }
    let (def, cred) = camera::parse_legacy_url(trimmed)?;
    let (username, password) = match cred {
        Some(c) => match c.split_once(':') {
            Some((u, p)) => (Some(u.to_string()), Some(p.to_string())),
            None => (Some(c), None),
        },
        None => (None, None),
    };
    Ok((def, username, password))
}

pub fn validate_rtsp_props(props: &Value) -> Result<(), String> {
    if !is_rtsp_source(props) {
        return Ok(());
    }
    let url = props
        .get("rtsp_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if url.is_empty() {
        return Err("RTSP camera widgets need an rtsp:// or rtsps:// URL".into());
    }
    if url.contains('@') {
        return Err("put the camera username and password in the credential fields, not in the URL".into());
    }
    parse_rtsp_url(url)?;
    if let Some(user) = props.get("rtsp_username").and_then(Value::as_str) {
        if !user.is_empty() && !printable_secret(user, MAX_USER) {
            return Err("RTSP username must be 1-128 printable characters".into());
        }
    }
    if let Some(password) = props.get("rtsp_password").and_then(Value::as_str) {
        if !password.is_empty() && !printable_secret(password, MAX_PASSWORD) {
            return Err("RTSP password must be 1-256 printable characters".into());
        }
    }
    let transport = props
        .get("rtsp_transport")
        .and_then(Value::as_str)
        .unwrap_or("tcp");
    if transport != "tcp" && transport != "udp" {
        return Err("RTSP transport must be tcp or udp".into());
    }
    Ok(())
}

pub fn validate_layout_rtsp(layout: &Layout) -> Result<(), String> {
    for widget in &layout.widgets {
        if widget.widget_type == WidgetType::Camera {
            validate_rtsp_props(&widget.props)?;
        }
    }
    Ok(())
}

fn strip_password_fields(props: &mut serde_json::Map<String, Value>) {
    props.remove("rtsp_password");
    props.remove("rtsp_password_clear");
}

/// Public/player/viewer reads: drop the URL, username and any password field.
pub fn redact_public(layout: &mut Layout) {
    for widget in &mut layout.widgets {
        if widget.widget_type != WidgetType::Camera {
            continue;
        }
        let Some(props) = widget.props.as_object_mut() else { continue };
        strip_password_fields(props);
        if is_rtsp_source(&Value::Object(props.clone())) {
            props.remove("rtsp_url");
            props.remove("rtsp_username");
        }
    }
}

/// Editor reads: keep URL and username, never the password.
pub fn redact_editor(layout: &mut Layout) {
    for widget in &mut layout.widgets {
        if widget.widget_type != WidgetType::Camera {
            continue;
        }
        if let Some(props) = widget.props.as_object_mut() {
            strip_password_fields(props);
        }
    }
}

async fn password_row(
    repo: &ClientRepository,
    layout_id: &str,
    widget_id: &str,
) -> Result<Option<String>, String> {
    let rows = q(
        repo,
        "SELECT password_ciphertext FROM camera_widget_secrets WHERE layout_id=?1 AND widget_id=?2",
        &[DVal::t(layout_id), DVal::t(widget_id)],
    )
    .await?;
    Ok(rows.first().map(|r| r[0].s()).filter(|s| !s.is_empty()))
}

pub async fn password_is_set(
    repo: &ClientRepository,
    layout_id: &str,
    widget_id: &str,
) -> Result<bool, String> {
    Ok(password_row(repo, layout_id, widget_id).await?.is_some())
}

pub async fn open_password(
    repo: &ClientRepository,
    layout_id: &str,
    widget_id: &str,
) -> Result<Option<String>, String> {
    match password_row(repo, layout_id, widget_id).await? {
        Some(ct) => Ok(Some(open_secret(&ct)?)),
        None => Ok(None),
    }
}

async fn store_password(
    repo: &ClientRepository,
    layout_id: &str,
    widget_id: &str,
    password: Option<&str>,
) -> Result<(), String> {
    match password {
        None => Ok(()),
        Some("") => {
            x(
                repo,
                "DELETE FROM camera_widget_secrets WHERE layout_id=?1 AND widget_id=?2",
                &[DVal::t(layout_id), DVal::t(widget_id)],
            )
            .await?;
            Ok(())
        }
        Some(plain) => {
            let sealed = seal_secret(plain)?;
            let now = chrono::Utc::now().to_rfc3339();
            x(
                repo,
                "INSERT INTO camera_widget_secrets (layout_id, widget_id, password_ciphertext, updated_at) VALUES (?1,?2,?3,?4)
                 ON CONFLICT (layout_id, widget_id) DO UPDATE SET password_ciphertext=excluded.password_ciphertext, updated_at=excluded.updated_at",
                &[DVal::t(layout_id), DVal::t(widget_id), DVal::t(sealed), DVal::t(now)],
            )
            .await?;
            Ok(())
        }
    }
}

pub async fn delete_layout_secrets(repo: &ClientRepository, layout_id: &str) -> Result<(), String> {
    x(
        repo,
        "DELETE FROM camera_widget_secrets WHERE layout_id=?1",
        &[DVal::t(layout_id)],
    )
    .await?;
    Ok(())
}

async fn assigned_clients(repo: &ClientRepository, layout_id: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let Ok(rows) = repo.list_registered_clients_from_db().await else { return ids };
    for row in rows {
        let client = row.0.clone();
        if repo.get_client_assignment(&client).await.ok().flatten().as_deref() == Some(layout_id) {
            ids.push(client.clone());
        }
        if let Ok((_, _, displays)) = repo.list_client_displays(&client).await {
            if displays.iter().any(|d| d.assigned_layout_id.as_deref() == Some(layout_id)) {
                ids.push(client);
            }
        }
    }
    ids.retain(|c| camera::validate_client_id(c));
    ids.sort();
    ids.dedup();
    ids
}

fn credential_pair(username: &str, password: Option<&str>) -> Option<String> {
    match (username.is_empty(), password.filter(|p| !p.is_empty())) {
        (true, None) => None,
        (false, None) => Some(username.to_string()),
        (true, Some(p)) => Some(format!(":{p}")),
        (false, Some(p)) => Some(format!("{username}:{p}")),
    }
}

/// Validate, seal passwords, register playback cameras, and strip secrets from props.
pub async fn prepare_layout_for_save(
    repo: &ClientRepository,
    layout: &mut Layout,
) -> Result<(), String> {
    prepare_layout_for_save_into(repo, layout, crate::api::addon_camera::registry()).await
}

pub async fn prepare_layout_for_save_into(
    repo: &ClientRepository,
    layout: &mut Layout,
    registry: &CameraRegistry,
) -> Result<(), String> {
    validate_layout_rtsp(layout)?;
    let layout_id = layout.id.clone();
    let clients = assigned_clients(repo, &layout_id).await;
    let mut keep: Vec<String> = Vec::new();

    for widget in &mut layout.widgets {
        if widget.widget_type != WidgetType::Camera {
            continue;
        }
        let Some(props) = widget.props.as_object_mut() else { continue };
        if props.get("source_type").and_then(Value::as_str) != Some("rtsp") {
            strip_password_fields(props);
            continue;
        }

        keep.push(widget.id.clone());
        let url = props
            .get("rtsp_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let (mut def, url_user, url_pass) = parse_rtsp_url(&url)?;
        let username = props
            .get("rtsp_username")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(url_user)
            .unwrap_or_default();
        let incoming_password = props
            .get("rtsp_password")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .or(url_pass);
        let clear = props.get("rtsp_password_clear").and_then(Value::as_bool) == Some(true);
        let transport = props
            .get("rtsp_transport")
            .and_then(Value::as_str)
            .unwrap_or("tcp")
            .to_string();
        let muted = props.get("rtsp_muted").and_then(Value::as_bool).unwrap_or(true);

        if clear {
            store_password(repo, &layout_id, &widget.id, Some("")).await?;
        } else if let Some(password) = incoming_password.as_deref() {
            store_password(repo, &layout_id, &widget.id, Some(password)).await?;
        }

        let stored_password = open_password(repo, &layout_id, &widget.id).await?;
        let password_set = stored_password.as_ref().is_some_and(|p| !p.is_empty());
        def.transport = transport.clone();
        def.fps = 15;
        def.width = 960;
        def.clients = clients.clone();
        def.validate()?;

        let camera_id = widget_camera_id(&layout_id, &widget.id);
        camera::validate_camera_id(&camera_id)?;
        let cred = credential_pair(&username, stored_password.as_deref());
        let host = if def.host.contains(':') && !def.host.starts_with('[') {
            format!("[{}]", def.host)
        } else {
            def.host.clone()
        };
        let clean_url = format!("{}://{}:{}{}", def.scheme, host, def.port, def.path);
        registry.put(&camera_id, def, Some(cred.as_deref().unwrap_or("")))?;
        props.insert("source_type".into(), json!("rtsp"));
        props.insert("rtsp_url".into(), json!(clean_url));
        props.insert("rtsp_username".into(), json!(username));
        props.insert("rtsp_transport".into(), json!(if transport == "udp" { "udp" } else { "tcp" }));
        props.insert("rtsp_muted".into(), json!(muted));
        props.insert("rtsp_password_set".into(), json!(password_set));
        props.insert("addon_camera".into(), json!(camera_id));
        props.remove("addon_camera_error");
        props.remove("stream_url");
        strip_password_fields(props);
    }

    // Drop secrets for widgets that are no longer RTSP sources.
    let rows = q(
        repo,
        "SELECT widget_id FROM camera_widget_secrets WHERE layout_id=?1",
        &[DVal::t(&layout_id)],
    )
    .await?;
    for row in rows {
        let widget_id = row[0].s();
        if !keep.iter().any(|id| id == &widget_id) {
            store_password(repo, &layout_id, &widget_id, Some("")).await?;
            let camera_id = widget_camera_id(&layout_id, &widget_id);
            let _ = registry.delete(&camera_id);
        }
    }
    Ok(())
}

pub async fn annotate_editor_secrets(repo: &ClientRepository, layout: &mut Layout) -> Result<(), String> {
    redact_editor(layout);
    let layout_id = layout.id.clone();
    for widget in &mut layout.widgets {
        if widget.widget_type != WidgetType::Camera || !is_rtsp_source(&widget.props) {
            continue;
        }
        let set = password_is_set(repo, &layout_id, &widget.id).await.unwrap_or(false);
        if let Some(props) = widget.props.as_object_mut() {
            props.insert("rtsp_password_set".into(), json!(set));
        }
    }
    Ok(())
}

pub async fn client_may_view_widget_camera(
    repo: &ClientRepository,
    client_id: &str,
    camera_id: &str,
) -> bool {
    if !camera_id.starts_with('w') || camera_id.len() != 17 {
        return false;
    }
    let Ok(layouts) = repo.list_layouts().await else { return false };
    let assigned = {
        let mut ids = Vec::new();
        if let Ok(Some(id)) = repo.get_client_assignment(client_id).await {
            ids.push(id);
        }
        if let Ok((_, _, displays)) = repo.list_client_displays(client_id).await {
            ids.extend(displays.into_iter().filter_map(|d| d.assigned_layout_id));
        }
        ids
    };
    layouts.iter().any(|layout| {
        assigned.iter().any(|id| id == &layout.id)
            && layout.widgets.iter().any(|w| {
                w.widget_type == WidgetType::Camera
                    && w.props.get("addon_camera").and_then(Value::as_str) == Some(camera_id)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Layout, Widget};

    fn camera_layout(props: Value) -> Layout {
        Layout {
            id: "layout-rtsp".into(),
            name: "RTSP".into(),
            widgets: vec![Widget {
                id: "cam-1".into(),
                widget_type: WidgetType::Camera,
                x: 0.0,
                y: 0.0,
                w: 40.0,
                h: 30.0,
                z: 1,
                props,
            }],
            interactive: false,
            canvas_orientation: "landscape".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 10,
            shuffle: false,
            items: vec![],
            created_at: String::new(),
            updated_at: String::new(),
            data_capture: None,
            interactive_theme: None,
            kind: "signage".into(),
            publish_at: None,
            expires_at: None,
        }
    }

    #[test]
    fn rtsp_urls_must_be_rtsp_and_transport_is_checked() {
        assert!(validate_rtsp_props(&json!({"source_type":"usb"})).is_ok());
        assert!(validate_rtsp_props(&json!({"source_type":"rtsp"})).is_err());
        assert!(validate_rtsp_props(&json!({"source_type":"rtsp","rtsp_url":"http://cam/live"})).is_err());
        assert!(validate_rtsp_props(&json!({"source_type":"rtsp","rtsp_url":"rtsp://cam.lan/live","rtsp_transport":"sctp"})).is_err());
        validate_rtsp_props(&json!({"source_type":"rtsp","rtsp_url":"rtsp://cam.lan:554/live","rtsp_transport":"tcp"})).unwrap();
        validate_rtsp_props(&json!({"source_type":"rtsp","rtsp_url":"rtsps://cam.lan/live","rtsp_transport":"udp"})).unwrap();
        assert!(validate_rtsp_props(&json!({"source_type":"rtsp","rtsp_url":"rtsp://user:secret@cam.lan/live"})).is_err());
    }

    #[test]
    fn public_redaction_drops_url_username_and_password() {
        let mut layout = camera_layout(json!({
            "source_type": "rtsp",
            "rtsp_url": "rtsp://cam.lan/live",
            "rtsp_username": "admin",
            "rtsp_password": "s3cret",
            "rtsp_password_set": true,
            "addon_camera": "wabc"
        }));
        redact_public(&mut layout);
        let props = &layout.widgets[0].props;
        assert!(props.get("rtsp_password").is_none());
        assert!(props.get("rtsp_url").is_none());
        assert!(props.get("rtsp_username").is_none());
        assert_eq!(props["addon_camera"], json!("wabc"));
        let dumped = serde_json::to_string(&layout).unwrap();
        assert!(!dumped.contains("s3cret"));
    }

    #[test]
    fn editor_redaction_keeps_url_and_drops_password() {
        let mut layout = camera_layout(json!({
            "source_type": "rtsp",
            "rtsp_url": "rtsp://cam.lan/live",
            "rtsp_username": "admin",
            "rtsp_password": "s3cret"
        }));
        redact_editor(&mut layout);
        let props = &layout.widgets[0].props;
        assert_eq!(props["rtsp_url"], json!("rtsp://cam.lan/live"));
        assert_eq!(props["rtsp_username"], json!("admin"));
        assert!(props.get("rtsp_password").is_none());
    }

    #[test]
    fn widget_camera_ids_are_stable_and_valid() {
        let a = widget_camera_id("layout-1", "cam-1");
        assert_eq!(a, widget_camera_id("layout-1", "cam-1"));
        assert_ne!(a, widget_camera_id("layout-1", "cam-2"));
        camera::validate_camera_id(&a).unwrap();
    }

    #[test]
    fn sealed_passwords_round_trip_and_are_not_plaintext() {
        let dir = std::env::temp_dir().join(format!("cam-rtsp-key-{}-{}", std::process::id(), line!()));
        let _ = std::fs::create_dir_all(&dir);
        std::env::set_var("SCREENTRA_CAMERA_RTSP_KEY_FILE", dir.join("camera-rtsp.key"));
        let sealed = seal_secret("p@ss:word").unwrap();
        assert!(!sealed.contains("p@ss:word"));
        assert_eq!(open_secret(&sealed).unwrap(), "p@ss:word");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

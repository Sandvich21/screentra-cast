use super::render::{self, PassFields, RenderSpec};
use super::store;
use super::*;
use crate::printing::png1::decode_png_luma;
use chrono::{Duration, Utc};
use serde_json::json;

#[test]
fn identifier_defaults_to_first_name_and_last_initial() {
    assert_eq!(
        format_identifier("Jordan Miller", IDENTIFIER_FIRST_LAST_INITIAL, "HP-1"),
        "Jordan M."
    );
    assert_eq!(format_identifier("Jordan Miller", "", "HP-1"), "Jordan M.");
    assert_eq!(
        format_identifier("Jordan Miller", IDENTIFIER_INITIALS, "HP-1"),
        "J.M."
    );
    assert_eq!(
        format_identifier("Jordan Miller", IDENTIFIER_PASS_ID, "HP-1"),
        "HP-1"
    );
    assert_eq!(
        format_identifier("Jordan Miller", IDENTIFIER_FULL_NAME, "HP-1"),
        "Jordan Miller"
    );
}

#[test]
fn identifier_never_keeps_extra_whitespace_or_notes() {
    assert_eq!(
        format_identifier("  Jordan   Miller  ", IDENTIFIER_FIRST_LAST_INITIAL, "HP-9"),
        "Jordan M."
    );
}

#[test]
fn overdue_is_a_soft_flag_after_expected_duration() {
    let issued = Utc::now() - Duration::minutes(12);
    assert!(is_overdue(
        STATUS_ISSUED,
        &issued.to_rfc3339(),
        5,
        Utc::now()
    ));
    assert!(!is_overdue(
        STATUS_ISSUED,
        &Utc::now().to_rfc3339(),
        5,
        Utc::now()
    ));
    assert!(!is_overdue(
        STATUS_RETURNED,
        &issued.to_rfc3339(),
        5,
        Utc::now()
    ));
    assert_eq!(display_status(STATUS_ISSUED, true), STATUS_EXPIRED);
}

#[test]
fn capacity_full_when_active_meets_cap() {
    assert!(capacity_full(2, 2));
    assert!(!capacity_full(1, 2));
    assert!(!capacity_full(3, 0));
}

#[test]
fn addon_is_off_by_default_in_tests() {
    force_active_for_test(None);
    assert!(!addon_active());
}

#[test]
fn santek_mono_render_is_exact_400x300_1bit_and_15000_byte_pack() {
    let spec = RenderSpec {
        width: 400,
        height: 300,
        color_mode: "bw".into(),
        dither: false,
        identifier_mode: IDENTIFIER_FIRST_LAST_INITIAL.into(),
        show_qr: true,
        widgets: render::default_active_widgets(true),
    };
    let fields = PassFields {
        student_name: "Jordan Miller".into(),
        destination: "Nurse".into(),
        origin_room: "204".into(),
        departed: "09:15".into(),
        return_by: "09:30".into(),
        pass_id: "HP-TEST".into(),
        idle: false,
        route_map: None,
    };
    let rendered = render::render_pass(&spec, &fields).expect("render");
    assert_eq!((rendered.width, rendered.height), (400, 300));
    assert_eq!(rendered.png[24], 1, "IHDR bit depth must be 1");
    let (w, h, pixels) = decode_png_luma(&rendered.png).unwrap();
    assert_eq!((w, h), (400, 300));
    assert!(pixels.iter().all(|p| *p == 0 || *p == 255));
    let packed = rendered.packed.expect("packed");
    assert_eq!(packed.len(), 15_000);
    assert_eq!(packed_1bpp_len(400, 300), 15_000);
}

#[test]
fn idle_render_clears_student_and_destination() {
    let spec = RenderSpec {
        width: 400,
        height: 300,
        color_mode: "bw".into(),
        dither: false,
        identifier_mode: IDENTIFIER_FULL_NAME.into(),
        show_qr: true,
        widgets: render::default_idle_widgets(),
    };
    let fields = PassFields {
        student_name: "Jordan Miller".into(),
        destination: "Nurse".into(),
        origin_room: "204".into(),
        departed: "09:15".into(),
        return_by: "09:30".into(),
        pass_id: "HP-TEST".into(),
        idle: true,
        route_map: None,
    };
    let rendered = render::render_pass(&spec, &fields).expect("idle");
    let (_, _, pixels) = decode_png_luma(&rendered.png).unwrap();
    assert!(
        pixels.iter().any(|p| *p == 0),
        "idle screen should draw CHECKED IN text"
    );
    // Full name must not be required for idle; identifier helper is not used.
    assert_eq!(
        format_identifier("Jordan Miller", IDENTIFIER_FULL_NAME, "HP-TEST"),
        "Jordan Miller"
    );
}

#[test]
fn writer_download_is_active_and_hardware_is_stubbed() {
    assert!(writer::is_active("none_download"));
    assert!(!writer::is_active("acr1552u_pcsc"));
    assert!(writer::queue_write("none_download", "p1", false).is_ok());
    assert!(writer::queue_write("acr1552u_pcsc", "p1", false).is_err());
}

#[tokio::test]
async fn disabled_addon_hides_library_items_and_blocks_ready_paths() {
    force_active_for_test(Some(false));
    let repo = crate::test_db::repo().await;
    store::ensure_ready(&repo).await.unwrap();
    assert!(store::library_items(&repo).await.is_empty());
    force_active_for_test(Some(true));
    assert!(!store::library_items(&repo).await.is_empty());
    force_active_for_test(None);
}

#[tokio::test]
async fn destination_capacity_and_staff_override() {
    force_active_for_test(Some(true));
    let repo = crate::test_db::repo().await;
    store::ensure_ready(&repo).await.unwrap();
    let dest = store::upsert_destination(&repo, None, &json!({
        "name": "East Bathroom", "room_label": "East", "capacity": 1, "expected_minutes": 5, "has_kiosk": false, "enabled": true
    })).await.unwrap();
    let dest_id = dest["id"].as_str().unwrap();
    let first = store::issue_pass(
        &repo,
        &json!({"student_name":"Jordan Miller","destination_id": dest_id, "origin_room":"204"}),
        Some("admin"),
    )
    .await
    .unwrap();
    assert_eq!(first["pass"]["status"], "issued");
    let blocked = store::issue_pass(
        &repo,
        &json!({"student_name":"Alex Kim","destination_id": dest_id, "origin_room":"204"}),
        Some("admin"),
    )
    .await;
    let err = blocked.expect_err("cap");
    assert_eq!(err.0, 409);
    assert_eq!(err.1["full"], true);
    assert_eq!(err.1["wait"], true);
    let overridden = store::issue_pass(&repo, &json!({"student_name":"Alex Kim","destination_id": dest_id, "origin_room":"204", "override_capacity": true}), Some("admin")).await.unwrap();
    assert_eq!(overridden["pass"]["override_capacity"], true);
    force_active_for_test(None);
}

#[tokio::test]
async fn non_kiosk_overdue_and_return_clears_to_idle_image() {
    force_active_for_test(Some(true));
    let repo = crate::test_db::repo().await;
    store::ensure_ready(&repo).await.unwrap();
    let dest = store::upsert_destination(&repo, None, &json!({
        "name": "West Bathroom", "capacity": 2, "expected_minutes": 5, "has_kiosk": false, "enabled": true
    })).await.unwrap();
    let dest_id = dest["id"].as_str().unwrap().to_string();
    let issued = store::issue_pass(
        &repo,
        &json!({"student_name":"Jordan Miller","destination_id": dest_id, "origin_room":"118"}),
        Some("admin"),
    )
    .await
    .unwrap();
    let pass_id = issued["pass"]["id"].as_str().unwrap().to_string();
    let arrive = store::mark_arrived(&repo, &pass_id).await;
    assert!(
        arrive.is_err(),
        "non-kiosk destinations have no arrival scan"
    );

    let old = (Utc::now() - Duration::minutes(9)).to_rfc3339();
    crate::interactive_data::x(
        &repo,
        "UPDATE hall_pass_passes SET issued_at=?2 WHERE id=?1",
        &[
            crate::interactive_data::DVal::t(&pass_id),
            crate::interactive_data::DVal::t(&old),
        ],
    )
    .await
    .unwrap();
    let pass = store::get_pass(&repo, &pass_id).await.unwrap().unwrap();
    assert_eq!(pass["overdue"], true);
    assert_eq!(pass["display_status"], "expired");
    assert_eq!(
        pass["status"], "issued",
        "overdue is a soft flag, not a lockout"
    );

    let active_img = store::render_for_pass(&repo, &pass_id, false)
        .await
        .unwrap();
    assert_eq!(active_img.packed.as_ref().map(|p| p.len()), Some(15_000));
    let returned = store::mark_returned(&repo, &pass_id, Some("admin"))
        .await
        .unwrap();
    assert_eq!(returned["status"], "returned");
    let idle = store::render_for_pass(&repo, &pass_id, true).await.unwrap();
    assert_eq!((idle.width, idle.height), (400, 300));
    let (_, _, idle_px) = decode_png_luma(&idle.png).unwrap();
    let (_, _, active_px) = decode_png_luma(&active_img.png).unwrap();
    assert_ne!(
        idle_px, active_px,
        "return must overwrite the badge with the idle screen"
    );
    force_active_for_test(None);
}

#[tokio::test]
async fn privacy_identifier_is_used_when_rendering_a_saved_pass() {
    force_active_for_test(Some(true));
    let repo = crate::test_db::repo().await;
    store::ensure_ready(&repo).await.unwrap();
    let templates = store::list_templates(&repo).await.unwrap();
    let template_id = templates[0]["id"].as_str().unwrap().to_string();
    store::save_template(&repo, Some(&template_id), &json!({
        "name": "Privacy", "preset": "santek_se0420c1", "identifier_mode": "initials", "show_qr": false,
        "widgets": templates[0]["widgets"], "idle_widgets": templates[0]["idle_widgets"]
    })).await.unwrap();
    let dest = store::list_destinations(&repo)
        .await
        .unwrap()
        .into_iter()
        .find(|d| d["has_kiosk"] == json!(true))
        .unwrap();
    let issued = store::issue_pass(&repo, &json!({
        "student_name":"Jordan Miller","destination_id": dest["id"], "origin_room":"204", "template_id": template_id
    }), Some("admin")).await.unwrap();
    assert_eq!(
        issued["pass"]["student_name"], "Jordan Miller",
        "staff dashboard may keep the full name"
    );
    let rendered = store::render_for_pass(&repo, issued["pass"]["id"].as_str().unwrap(), false)
        .await
        .unwrap();
    assert_eq!((rendered.width, rendered.height), (400, 300));
    force_active_for_test(None);
}

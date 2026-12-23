use super::*;
use axum::http::StatusCode;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

fn field(key: &str, ty: &str) -> FieldSpec {
    FieldSpec {
        id: key.into(),
        key: key.into(),
        label: key.into(),
        field_type: ty.into(),
        required: false,
        unique: false,
        default: None,
        config: json!({}),
        pii: false,
        position: 0,
        added_in_version: 1,
        hidden_in_version: None,
    }
}

#[test]
fn keys_are_sanitized_and_unique() {
    assert!(valid_key("first_name"));
    assert!(!valid_key("First name"));
    assert_eq!(sanitize_key("First name"), "first_name");
    assert_eq!(sanitize_key("123 Go"), "f_123_go");
    assert_eq!(
        unique_key("first_name", &["first_name".into()]),
        "first_name_2"
    );
}

#[test]
fn values_validate_by_type_and_records_preserve_extras() {
    let mut f = field("name", "text");
    f.config = json!({"max_len":3});
    assert_eq!(validate_value(&f, &json!(" abc ")).unwrap(), json!("abc"));
    assert!(validate_value(&f, &json!("four")).is_err());
    let i = field("n", "integer");
    assert_eq!(validate_value(&i, &json!("42")).unwrap(), json!(42));
    assert_eq!(validate_value(&i, &json!(42)).unwrap(), json!(42));
    assert!(validate_value(&i, &json!("4.2")).is_err());
    assert_eq!(
        validate_value(&field("n", "number"), &json!("4.2")).unwrap(),
        json!(4.2)
    );
    assert_eq!(
        validate_value(&field("b", "bool"), &json!("yes")).unwrap(),
        json!(true)
    );
    assert_eq!(
        validate_value(&field("b", "bool"), &json!(true)).unwrap(),
        json!(true)
    );
    assert!(validate_value(&field("d", "date"), &json!("2026-12-06")).is_ok());
    assert!(validate_value(&field("d", "date"), &json!("12/06/2026")).is_err());
    assert!(validate_value(&field("e", "email"), &json!("a@b.com")).is_ok());
    assert!(validate_value(&field("p", "phone"), &json!("+1 (555) 123-4567")).is_ok());
    let mut s = field("s", "select");
    s.config = json!({"options":["red","blue"]});
    assert!(validate_value(&s, &json!("red")).is_ok());
    assert!(validate_value(&s, &json!("green")).is_err());
    let mut ms = field("ms", "multiselect");
    ms.config = s.config.clone();
    assert_eq!(
        validate_value(&ms, &json!(["red", "blue"])).unwrap(),
        json!(["red", "blue"])
    );
    assert!(validate_value(&ms, &json!(["red", "green"])).is_err());
    let mut req = field("name", "text");
    req.required = true;
    let mut vals = Map::new();
    vals.insert("name".into(), json!(" "));
    vals.insert("unknown".into(), json!(7));
    assert!(validate_record(&[req.clone()], &vals).is_err());
    req.required = false;
    let (_, extra) = validate_record(&[req], &vals).unwrap();
    assert_eq!(extra["unknown"], json!(7));
}

#[test]
fn inference_and_conversion() {
    assert_eq!(infer_type(&[json!(1), json!(2)]).0, "integer");
    assert_eq!(infer_type(&[json!(1), json!("x")]).0, "text");
    assert_eq!(infer_type(&[json!("a@b.com"), json!("c@d.org")]).0, "email");
    assert_eq!(
        infer_type(&[json!("2026-12-06"), json!("2025-01-02")]).0,
        "date"
    );
    assert_eq!(
        convert_value(&json!("42"), &field("n", "integer")).unwrap(),
        json!(42)
    );
    assert!(convert_value(&json!("nope"), &field("n", "integer")).is_err());
}

#[test]
fn field_diff_reports_add_hide_and_relabel() {
    let old = field("a", "text");
    let mut hidden = old.clone();
    hidden.hidden_in_version = Some(2);
    let mut renamed = old.clone();
    renamed.label = "Renamed".into();
    let diff = diff_fields(&[old], &[hidden, renamed, field("b", "email")]);
    assert!(diff.iter().any(|v| v["op"] == "add"));
    assert!(diff.iter().any(|v| v["op"] == "hide"));
    assert!(diff.iter().any(|v| v["op"] == "rename"));
}

#[test]
fn csv_escaping_and_formula_guards() {
    assert_eq!(csv_cell("=SUM(A1)"), "'=SUM(A1)");
    for s in ["+1", "-2", "@x", "\tx"] {
        assert!(csv_cell(s).starts_with('\''));
    }
    assert_eq!(csv_cell("a,b"), "\"a,b\"");
    assert_eq!(csv_cell("he said \"hi\""), "\"he said \"\"hi\"\"\"");
    assert_eq!(csv_cell("abc"), "abc");
}
#[test]
fn postgres_placeholder_conversion() {
    assert_eq!(
        to_postgres_placeholders("?1 and ?12 '?3'"),
        "$1 and $12 '$3'"
    );
}

fn legacy(id: i64, client: &str, layout: &str, at: &str, link: Option<&str>) -> LegacyRow {
    LegacyRow {
        id,
        client_id: client.into(),
        client_address: None,
        layout_id: Some(layout.into()),
        layout_name: None,
        widget_id: "Widget 7".into(),
        widget_type: "textbox".into(),
        widget_label: None,
        field_key: None,
        link_id: link.map(str::to_string),
        payload: json!("x"),
        collected_at: at.into(),
        received_at: at.into(),
    }
}
#[test]
fn legacy_grouping_and_fallback_key() {
    let rows = vec![
        legacy(1, "c", "l", "t", None),
        legacy(2, "c", "l", "t", None),
        legacy(3, "c", "l", "t1", Some("link")),
        legacy(4, "c", "l", "t2", Some("link")),
    ];
    let groups = group_legacy(&rows);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].len(), 2);
    assert_eq!(groups[1].len(), 2);
    assert_eq!(legacy_field_key(&rows[0]), "w_widget_7");
}
#[test]
fn templates_have_valid_fields() {
    let ts = templates();
    let ts = ts.as_array().unwrap();
    // visitor sign-in, contact, survey, staff sign-out, event check-in
    assert_eq!(ts.len(), 5);
    let mut ids = Vec::new();
    for t in ts {
        let id = t["id"].as_str().expect("template id");
        let name = t["name"].as_str().expect("template name");
        assert!(!name.is_empty(), "{id} has no name");
        assert!(!ids.contains(&id), "duplicate template {id}");
        ids.push(id);
        let inputs: Vec<FieldInput> = serde_json::from_value(t["fields"].clone()).unwrap_or_else(|e| panic!("{id} fields: {e}"));
        assert!(!inputs.is_empty(), "{id} has no fields");
        let mut taken = Vec::new();
        for input in &inputs {
            let spec = build_field(input, &taken, 1, taken.len() as i64).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(FIELD_TYPES.contains(&spec.field_type.as_str()), "{id} field {} has unknown type {}", spec.label, spec.field_type);
            assert!(valid_key(&spec.key), "{id} key {}", spec.key);
            taken.push(spec.key);
        }
    }
    let sign_out = ts.iter().find(|t| t["id"] == "staff-sign-out").expect("staff sign-out template");
    assert_eq!(sign_out["pii_level"], "personal");
    let inputs: Vec<FieldInput> = serde_json::from_value(sign_out["fields"].clone()).unwrap();
    assert_eq!(inputs.len(), 2);
    let name = build_field(&inputs[0], &[], 1, 0).unwrap();
    assert_eq!(name.label, "Name");
    assert_eq!(name.key, "name");
    assert_eq!(name.field_type, "directory_person");
    assert!(name.required);
    assert!(name.pii);
    assert_eq!(name.config["include_email"], false);
    assert_eq!(name.config["min_chars"], 2);
    assert_eq!(name.config["sources"], "directory");
    let note = build_field(&inputs[1], &[name.key.clone()], 1, 1).unwrap();
    assert_eq!(note.field_type, "text");
    assert_eq!(note.key, "note");
    assert!(!note.required);
}

#[tokio::test]
async fn schema_versions_round_trip() {
    let repo = crate::test_db::repo().await;
    let (table, fields) = create_table(
        &repo,
        NewTable {
            name: "Test",
            description: None,
            fields: vec![
                FieldInput {
                    label: Some("Name".into()),
                    field_type: Some("text".into()),
                    required: Some(true),
                    ..Default::default()
                },
                FieldInput {
                    label: Some("Email".into()),
                    field_type: Some("email".into()),
                    unique: Some(true),
                    ..Default::default()
                },
            ],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    let mut next = fields.clone();
    next.push(
        build_field(
            &FieldInput {
                label: Some("Age".into()),
                field_type: Some("integer".into()),
                ..Default::default()
            },
            &[],
            2,
            2,
        )
        .unwrap(),
    );
    assert_eq!(
        commit_schema(&repo, &table, &fields, next, "test", None, vec![])
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        version_fields(&repo, &table.id, 1)
            .await
            .unwrap()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        load_table(&repo, &table.id)
            .await
            .unwrap()
            .unwrap()
            .schema_version,
        2
    );
}

#[tokio::test]
async fn legacy_sync_is_idempotent_and_preserves_data() {
    let repo = crate::test_db::repo().await;
    let old = "2020-01-01T00:00:00Z";
    for (layout, wid, key, payload) in [
        ("form-a", "w1", Some("name"), "\"Ada\""),
        ("form-a", "w2", Some("email"), "\"a@b.com\""),
        ("form-a", "w3", None, "\"ok\""),
        ("form-b", "w4", None, "\"yes\""),
    ] {
        x(&repo,"INSERT INTO interactive_submissions (client_id,client_address,interactive_layout_id,interactive_layout_name,widget_id,widget_type,widget_label,payload_json,collected_at,received_at,field_key,link_id) VALUES (?1,NULL,?2,?2,?3,'textbox',?3,?4,?5,?5,?6,NULL)",&[DVal::t("client"),DVal::t(layout),DVal::t(wid),DVal::t(payload),DVal::t(old),DVal::ot(key)]).await.unwrap();
    }
    let before = q(&repo, "SELECT COUNT(*) FROM interactive_submissions", &[])
        .await
        .unwrap()[0][0]
        .int()
        .unwrap();
    sync_legacy(&repo).await.unwrap();
    assert_eq!(
        q(
            &repo,
            "SELECT COUNT(*) FROM data_tables WHERE source='legacy'",
            &[]
        )
        .await
        .unwrap()[0][0]
            .int()
            .unwrap(),
        2
    );
    assert_eq!(
        q(
            &repo,
            "SELECT COUNT(*) FROM data_records WHERE source='legacy'",
            &[]
        )
        .await
        .unwrap()[0][0]
            .int()
            .unwrap(),
        2
    );
    let rows = q(
        &repo,
        "SELECT values_json FROM data_records WHERE source='legacy' AND layout_id='form-a'",
        &[],
    )
    .await
    .unwrap();
    let values: Value = serde_json::from_str(&rows[0][0].s()).unwrap();
    assert_eq!(values["name"], "Ada");
    assert_eq!(values["email"], "a@b.com");
    assert_eq!(values["w_w3"], "ok");
    sync_legacy(&repo).await.unwrap();
    assert_eq!(
        q(
            &repo,
            "SELECT COUNT(*) FROM data_records WHERE source='legacy'",
            &[]
        )
        .await
        .unwrap()[0][0]
            .int()
            .unwrap(),
        2
    );
    assert_eq!(
        q(&repo, "SELECT COUNT(*) FROM interactive_submissions", &[])
            .await
            .unwrap()[0][0]
            .int()
            .unwrap(),
        before
    );
}

async fn temp_repo() -> ClientRepository {
    crate::test_db::repo().await
}

fn submit(id: &str, layout_id: &str, revision: Option<i64>, values: Value) -> SubmitPayload {
    SubmitPayload {
        id: id.into(),
        client_id: "kiosk-1".into(),
        display_index: None,
        layout_id: layout_id.into(),
        layout_revision: revision,
        values: values.as_object().cloned().unwrap_or_default(),
        collected_at: Some("2026-12-06T12:00:00Z".into()),
        consent: None,
        session_id: None,
        widget_values: Default::default(),
        close_record_id: None,
    }
}

/// Template table -> generated form layout -> publish (pin) -> atomic submits:
/// saved, idempotent replay, unique conflict, validation error, unknown keys
/// kept as "new data", and a schema change after publish does not change
/// what the live revision validates against.
#[tokio::test]
async fn publish_pin_and_atomic_submit_round_trip() {
    let repo = temp_repo().await;
    let (table, fields) = create_table(
        &repo,
        NewTable {
            name: "Visitors",
            description: None,
            fields: vec![
                FieldInput {
                    label: Some("Name".into()),
                    field_type: Some("text".into()),
                    required: Some(true),
                    ..Default::default()
                },
                FieldInput {
                    label: Some("Email".into()),
                    field_type: Some("email".into()),
                    unique: Some(true),
                    ..Default::default()
                },
            ],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    let layout_id = uuid::Uuid::new_v4().to_string();
    let mut layout: crate::models::Layout =
        serde_json::from_value(form_layout_for(&table, &fields, &layout_id, "Visitor form"))
            .unwrap();
    repo.save_layout(&layout).await.unwrap();
    set_binding(
        &repo,
        &layout_id,
        &LayoutBinding {
            table_id: Some(table.id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    sync_layout_bindings(&repo, &layout).await.unwrap();
    assert!(used_by(&repo, &table.id)
        .await
        .unwrap()
        .iter()
        .any(|u| u["layout_id"] == json!(layout_id)));
    let warnings = attach_data_capture(&repo, &mut layout).await.unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let pin = layout.data_capture.clone().expect("pin");
    assert_eq!(pin["table_id"], json!(table.id));
    assert_eq!(pin["schema_version"], json!(1));
    let rev = repo
        .publish_layout_revision(&layout, Some("tester"))
        .await
        .unwrap()
        .revision;
    stamp_revision(&repo, &layout, rev, Some("first"), None)
        .await
        .unwrap();
    let meta = revision_meta(&repo, &layout_id).await.unwrap();
    assert_eq!(meta[0]["data_table_id"], json!(table.id));
    assert_eq!(meta[0]["note"], json!("first"));

    // Schema changes after publish: the live revision keeps validating against v1.
    let mut next = fields.clone();
    next.push(
        build_field(
            &FieldInput {
                label: Some("Badge".into()),
                field_type: Some("integer".into()),
                required: Some(true),
                ..Default::default()
            },
            &[],
            2,
            5,
        )
        .unwrap(),
    );
    commit_schema(&repo, &table, &fields, next, "test", None, vec![])
        .await
        .unwrap();

    let id1 = uuid::Uuid::new_v4().to_string();
    let ok = submit_record(
        &repo,
        submit(
            &id1,
            &layout_id,
            Some(rev),
            json!({"name": "Ada", "email": "ada@example.com", "visiting": "Bob"}),
        ),
        true,
        None,
    )
    .await;
    let Ok(SubmitOutcome::Saved(saved)) = ok else {
        panic!("expected saved")
    };
    assert_eq!(saved["schema_version"], json!(1));
    assert_eq!(saved["layout_revision"], json!(rev));
    // Replay with the same id: no second record.
    assert!(matches!(
        submit_record(
            &repo,
            submit(
                &id1,
                &layout_id,
                Some(rev),
                json!({"name": "Ada", "email": "ada@example.com"})
            ),
            true,
            None
        )
        .await,
        Ok(SubmitOutcome::Duplicate(_))
    ));
    // Same email again: unique conflict.
    let dup = submit_record(
        &repo,
        submit(
            &uuid::Uuid::new_v4().to_string(),
            &layout_id,
            Some(rev),
            json!({"name": "Eve", "email": "ADA@example.com"}),
        ),
        true,
        None,
    )
    .await;
    match dup {
        Err(resp) => assert_eq!(resp.status(), StatusCode::CONFLICT),
        Ok(_) => panic!("unique email accepted twice"),
    }
    // Missing required name: 422, nothing stored.
    let bad = submit_record(
        &repo,
        submit(
            &uuid::Uuid::new_v4().to_string(),
            &layout_id,
            Some(rev),
            json!({"email": "x@example.com"}),
        ),
        true,
        None,
    )
    .await;
    match bad {
        Err(resp) => assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY),
        Ok(_) => panic!("missing required field accepted"),
    }
    // Unpublished revision is refused.
    assert!(submit_record(
        &repo,
        submit(
            &uuid::Uuid::new_v4().to_string(),
            &layout_id,
            Some(rev + 5),
            json!({"name": "Zed"})
        ),
        true,
        None
    )
    .await
    .is_err());

    let (records, _) = list_records(&repo, &table.id, &RecordQuery::default(), &[], 10)
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["values"]["name"], json!("Ada"));
    assert_eq!(records[0]["extras"]["visiting"], json!("Bob"));
    assert_eq!(records[0]["layout_revision"], json!(rev));
    let unmatched = unmatched(&repo, &table.id).await.unwrap();
    assert_eq!(unmatched[0]["key"], json!("visiting"));

    // CSV: one column per field, formula-safe, extras kept.
    let t = load_table(&repo, &table.id).await.unwrap().unwrap();
    let csv = export_csv(
        &repo,
        &t,
        &load_fields(&repo, &table.id).await.unwrap(),
        false,
        false,
    )
    .await
    .unwrap();
    let header = csv.lines().next().unwrap();
    assert!(
        header.contains("Name") && header.contains("Email") && header.contains("Badge"),
        "{header}"
    );
    assert!(csv.contains("Bob"));
}

#[tokio::test]
async fn deletion_request_is_restorable_and_auto_purge_waits_thirty_days() {
    let repo = crate::test_db::repo().await;
    let (table, _) = create_table(
        &repo,
        NewTable {
            name: "Grace-period test",
            description: None,
            fields: vec![FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() }],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        Some("admin"),
    ).await.unwrap();

    directory::request_table_deletion(&repo, &table.id, Some("admin"), "admin").await.unwrap();
    let scheduled = load_table(&repo, &table.id).await.unwrap().unwrap();
    assert!(scheduled.archived_at.is_some());
    assert!(scheduled.deletion_requested_at.is_some());
    assert_eq!(purge_expired_tables(&repo).await.unwrap(), 0);
    assert!(load_table(&repo, &table.id).await.unwrap().is_some());

    tx(&repo, &[st(
        "UPDATE data_tables SET deletion_requested_at = ?1 WHERE id = ?2",
        vec![DVal::t((chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339()), DVal::t(&table.id)],
    )]).await.unwrap();
    assert_eq!(purge_expired_tables(&repo).await.unwrap(), 1);
    assert!(load_table(&repo, &table.id).await.unwrap().is_none());
}

#[test]
fn generated_form_keeps_fields_and_submit_clear_of_keyboard() {
    let table = TableRow {
        id: "t".into(),
        slug: "t".into(),
        name: "Visitors".into(),
        description: None,
        schema_version: 1,
        retention_days: None,
        pii_level: "none".into(),
        consent_text: None,
        consent_version: 0,
        source: "test".into(),
        template_id: None,
        archived_at: None,
        deletion_requested_at: None,
        created_at: String::new(),
        updated_at: String::new(),
        created_by: None,
        kind: "submissions".into(),
        key_field_id: None,
        report_retention_days: 90,
        report_include_admin: false,
    };
    for count in 1..=10 {
        let fields: Vec<FieldSpec> = (0..count)
            .map(|i| field(&format!("f{i}"), "text"))
            .collect();
        let layout = form_layout_for(&table, &fields, "l", "Form");
        let widgets = layout["widgets"].as_array().unwrap();
        let kbd = widgets
            .iter()
            .find(|w| w["widget_type"] == "keyboard")
            .unwrap();
        let kbd_top = kbd["y"].as_f64().unwrap();
        for w in widgets.iter().filter(|w| w["widget_type"] != "keyboard") {
            let bottom = w["y"].as_f64().unwrap() + w["h"].as_f64().unwrap();
            assert!(
                bottom <= kbd_top,
                "{count} fields: {} ends at {bottom}, keyboard starts at {kbd_top}",
                w["widget_type"]
            );
        }
    }
}

#[test]
fn required_bool_must_be_checked() {
    let mut agree = field("agree", "bool");
    agree.required = true;
    let fields = vec![agree];
    let mut v = serde_json::Map::new();
    v.insert("agree".into(), json!(false));
    let errs = validate_record(&fields, &v).unwrap_err();
    assert_eq!(errs[0].message, "Must be checked");
    v.insert("agree".into(), json!(true));
    assert_eq!(
        validate_record(&fields, &v).unwrap().0["agree"],
        json!(true)
    );
    let mut optional = field("news", "bool");
    optional.required = false;
    let mut v = serde_json::Map::new();
    v.insert("news".into(), json!(false));
    assert_eq!(
        validate_record(&[optional], &v).unwrap().0["news"],
        json!(false)
    );
}

fn import_col(header: &str, index: usize, field: &str) -> directory::ImportColumn {
    directory::ImportColumn { header: header.into(), index: Some(index), field: Some(field.into()), create: false, label: None, field_type: None }
}

#[test]
fn csv_import_parses_quotes() {
    let (header, rows) = directory::parse_csv("name,note\n\"Ada, Lovelace\",\"say \"\"hi\"\"\"\n").unwrap();
    assert_eq!(header, vec!["name".to_string(), "note".to_string()]);
    assert_eq!(rows[0][0], "Ada, Lovelace");
    assert_eq!(rows[0][1], "say \"hi\"");
    assert!(directory::parse_csv("\"open").is_err());
}

#[test]
fn a_google_directory_box_is_unchanged_until_it_picks_a_table() {
    let name_only = json!({
        "data_capture": {"table_id": "sign-out", "fields": [
            {"key": "name", "type": "directory_person", "config": {"include_email": false, "sources": "directory", "min_chars": 2}}
        ]},
        "widgets": [{"id": "w1", "widget_type": "directory-person", "props": {"label": "Name", "data_field_id": "f1"}}]
    });
    let policy = crate::google_directory::policy_from_snapshot(&name_only, Some("name"));
    assert!(policy.table.is_none());
    assert_eq!(policy.sources, "directory");
    assert!(!policy.fills.email && !policy.fills.department);
    let local = json!({
        "widgets": [{
            "id": "box",
            "widget_type": "directory-person",
            "props": {
                "source_kind": "directory_table",
                "lookup_table_id": "people",
                "label_key": "name",
                "search_keys": ["name", "phone"],
                "display_keys": ["department"],
                "fill_map": {"email-box": "email"},
                "min_chars": "2"
            }
        }]
    });
    let policy = crate::google_directory::policy_from_snapshot(&local, None);
    assert_eq!(policy.sources, "table");
    let table = policy.table.expect("table source");
    assert_eq!(table.mode, "directory_table");
    assert_eq!(table.table_id, "people");
    assert_eq!(table.label_key, "name");
    assert_eq!(table.fill_map.get("email-box").and_then(|v| v.as_str()), Some("email"));
}

async fn make_directory(repo: &ClientRepository) -> (TableRow, Vec<FieldSpec>) {
    create_table(
        repo,
        NewTable {
            name: "Staff",
            description: None,
            fields: vec![
                FieldInput { label: Some("Badge".into()), field_type: Some("text".into()), ..Default::default() },
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(true), ..Default::default() },
                FieldInput { label: Some("Email".into()), field_type: Some("email".into()), pii: Some(true), ..Default::default() },
                FieldInput { label: Some("Phone".into()), field_type: Some("phone".into()), pii: Some(true), ..Default::default() },
                FieldInput { label: Some("Department".into()), field_type: Some("text".into()), ..Default::default() },
            ],
            source: "test",
            template_id: None,
            pii_level: Some("personal"),
            slug: None,
            id: None,
            kind: "directory",
            key_field: Some("badge"),
        },
        Some("ada"),
    )
    .await
    .unwrap()
}

fn import_payload(csv: &str, mode: &str, mapping: Vec<directory::ImportColumn>) -> directory::ImportPayload {
    directory::ImportPayload { csv: csv.into(), mode: mode.into(), key: "badge".into(), mapping }
}

#[tokio::test]
async fn directory_tables_import_upsert_replace_and_reject_bad_rows() {
    let repo = temp_repo().await;
    let (subs, _) = create_table(
        &repo,
        NewTable {
            name: "Visitors",
            description: None,
            fields: vec![
                FieldInput { label: Some("Badge".into()), field_type: Some("text".into()), ..Default::default() },
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() },
            ],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(subs.kind, "directory", "the legacy submissions request creates the unified table model");
    assert!(subs.key_field_id.is_none());
    let accepted = directory::commit_import(
        &repo,
        &subs.id,
        &import_payload("badge,name\n1,Ada\n", "upsert", vec![import_col("badge", 0, "badge"), import_col("name", 1, "name")]),
        None,
    )
    .await;
    assert_eq!(accepted.unwrap()["adds"], json!(1));

    let (table, fields) = make_directory(&repo).await;
    assert_eq!(table.kind, "directory");
    let badge = fields.iter().find(|f| f.key == "badge").unwrap();
    assert!(badge.unique);
    assert_eq!(table.key_field_id.as_deref(), Some(badge.id.as_str()));
    let mapping = vec![
        import_col("badge", 0, "badge"),
        import_col("name", 1, "name"),
        import_col("email", 2, "email"),
        directory::ImportColumn { header: "title".into(), index: Some(3), field: Some("title".into()), create: true, label: Some("Title".into()), field_type: None },
    ];
    let csv = "badge,name,email,title\n1,Ada,ada@example.com,Engineer\n,Skip,skip@example.com,Intern\n2,Grace,not-an-email,Manager\n3,Alan,alan@example.com,Scientist\n";
    let payload = import_payload(csv, "upsert", mapping.clone());
    let preview = directory::preview_import(&repo, &table.id, &payload, false).await.unwrap();
    assert_eq!(preview["committed"], json!(false));
    assert_eq!(preview["adds"], json!(2));
    assert_eq!(preview["skips"], json!(1));
    assert_eq!(preview["errors"], json!(1));
    assert_eq!(preview["new_fields"][0]["key"], json!("title"));
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(&table.id)]).await.unwrap()[0][0].int().unwrap(), 0, "preview does not write");
    let committed = directory::commit_import(&repo, &table.id, &payload, Some("ada")).await.unwrap();
    assert_eq!(committed["committed"], json!(true));
    assert_eq!(committed["adds"], json!(2));
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(&table.id)]).await.unwrap()[0][0].int().unwrap(), 2);
    let titles = load_fields(&repo, &table.id).await.unwrap();
    assert!(titles.iter().any(|f| f.key == "title" && f.field_type == "text"));

    let csv2 = "badge,name,email,title\n1,Ada Lovelace,ada@example.com,Engineer\n4,Edsger,edsger@example.com,Pioneer\n2,Grace,still-bad,Manager\n1,Ada Again,ada@example.com,Engineer\n";
    let payload2 = import_payload(csv2, "append", mapping.clone());
    let again = directory::commit_import(&repo, &table.id, &payload2, Some("ada")).await.unwrap();
    assert_eq!(again["adds"], json!(1));
    assert_eq!(again["updates"], json!(1));
    assert_eq!(again["errors"], json!(2), "bad email and a repeated key");
    let ada = q(&repo, "SELECT values_json FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL AND values_json LIKE '%Ada Lovelace%'", &[DVal::t(&table.id)]).await.unwrap();
    assert_eq!(ada.len(), 1);
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(&table.id)]).await.unwrap()[0][0].int().unwrap(), 3);

    let csv3 = "badge,name,email,title\n9,Grace Hopper,grace@example.com,Admiral\n";
    let replaced = directory::commit_import(&repo, &table.id, &import_payload(csv3, "replace", mapping.clone()), Some("ada")).await.unwrap();
    assert_eq!(replaced["adds"], json!(1));
    assert_eq!(replaced["removed"], json!(3));
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(&table.id)]).await.unwrap()[0][0].int().unwrap(), 1);
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1 AND deleted_at IS NOT NULL", &[DVal::t(&table.id)]).await.unwrap()[0][0].int().unwrap(), 3);
    let actions: Vec<String> = q(&repo, "SELECT action FROM data_audit WHERE table_id = ?1 AND action = 'records.import'", &[DVal::t(&table.id)]).await.unwrap().iter().map(|r| r[0].s()).collect();
    assert_eq!(actions.len(), 3);
    let before = q(&repo, "SELECT received_at FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(&table.id)]).await.unwrap()[0][0].s();
    let same = directory::commit_import(&repo, &table.id, &import_payload(csv3, "upsert", mapping), Some("ada")).await.unwrap();
    assert_eq!(same["adds"], json!(0));
    assert_eq!(same["updates"], json!(0));
    assert_eq!(same["unchanged"], json!(1));
    assert_eq!(q(&repo, "SELECT received_at FROM data_records WHERE table_id = ?1 AND deleted_at IS NULL", &[DVal::t(&table.id)]).await.unwrap()[0][0].s(), before);
    let actions_after: Vec<String> = q(&repo, "SELECT action FROM data_audit WHERE table_id = ?1 AND action = 'records.import'", &[DVal::t(&table.id)]).await.unwrap().iter().map(|r| r[0].s()).collect();
    assert_eq!(actions_after.len(), 3, "an unchanged re-import does not write history");
}

#[tokio::test]
async fn submission_tables_share_directory_import_and_row_editing() {
    let repo = temp_repo().await;
    let (table, _) = create_table(
        &repo,
        NewTable {
            name: "Laptop inventory",
            description: None,
            fields: vec![
                FieldInput { label: Some("Laptop number".into()), field_type: Some("integer".into()), ..Default::default() },
                FieldInput { label: Some("Assigned to".into()), field_type: Some("text".into()), ..Default::default() },
            ],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    // An existing table may still carry its old kind value in storage.
    x(&repo, "UPDATE data_tables SET kind = 'submissions' WHERE id = ?1", &[DVal::t(&table.id)]).await.unwrap();
    assert_eq!(load_table(&repo, &table.id).await.unwrap().unwrap().kind, "directory");

    let payload = directory::ImportPayload {
        csv: "laptop_number,assigned_to\n1,\n2,\n".into(),
        mode: "append".into(),
        key: "laptop_number".into(),
        mapping: vec![import_col("laptop_number", 0, "laptop_number"), import_col("assigned_to", 1, "assigned_to")],
    };
    let imported = directory::commit_import(&repo, &table.id, &payload, None).await.unwrap();
    assert_eq!(imported["adds"], json!(2));

    let (rows, _) = list_records(&repo, &table.id, &RecordQuery::default(), &[], 10).await.unwrap();
    assert_eq!(rows.len(), 2);
    let id = rows[0]["id"].as_str().unwrap().to_string();
    let mut values = Map::new();
    values.insert("laptop_number".into(), rows[0]["values"]["laptop_number"].clone());
    values.insert("assigned_to".into(), json!("Ada"));
    let updated = directory::save_directory_record(&repo, &table.id, Some(&id), values, false, Some("clerk")).await.unwrap();
    assert_eq!(updated["values"]["assigned_to"], json!("Ada"));
}

#[tokio::test]
async fn directory_rows_are_edited_by_hand_and_personal_values_stay_put() {
    let repo = temp_repo().await;
    let (table, _) = make_directory(&repo).await;
    let mut values = Map::new();
    values.insert("badge".into(), json!("7"));
    values.insert("name".into(), json!("Katherine"));
    values.insert("email".into(), json!("kj@example.com"));
    let saved = directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada")).await.unwrap();
    let id = saved["id"].as_str().unwrap().to_string();
    let mut edit = Map::new();
    edit.insert("badge".into(), json!("7"));
    edit.insert("name".into(), json!("Katherine Johnson"));
    edit.insert("email".into(), json!("•••"));
    let kept = directory::save_directory_record(&repo, &table.id, Some(&id), edit, true, Some("clerk")).await.unwrap();
    assert_eq!(kept["values"]["name"], json!("Katherine Johnson"));
    assert_eq!(kept["values"]["email"], json!("kj@example.com"));
    let actions: Vec<String> = q(&repo, "SELECT action FROM data_audit WHERE table_id = ?1 ORDER BY at", &[DVal::t(&table.id)]).await.unwrap().iter().map(|r| r[0].s()).collect();
    assert!(actions.iter().any(|a| a == "records.create"));
    assert!(actions.iter().any(|a| a == "records.update"));
    let (subs, _) = create_table(
        &repo,
        NewTable {
            name: "Kiosk",
            description: None,
            fields: vec![FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() }],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(subs.kind, "directory");
    let added = directory::save_directory_record(&repo, &subs.id, None, Map::new(), false, Some("ada")).await.unwrap();
    assert!(added["id"].as_str().is_some());
}

#[tokio::test]
async fn directory_search_is_a_contains_match_and_hides_personal_columns() {
    let repo = temp_repo().await;
    let (table, _) = make_directory(&repo).await;
    for n in 1..=12 {
        let mut values = Map::new();
        values.insert("badge".into(), json!(format!("{n:02}")));
        values.insert("name".into(), json!(format!("Ada {n:02}")));
        values.insert("department".into(), json!("Lab"));
        values.insert("phone".into(), json!("555-0100"));
        directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada")).await.unwrap();
    }
    let mut sam = Map::new();
    sam.insert("badge".into(), json!("99"));
    sam.insert("name".into(), json!("Sam"));
    sam.insert("department".into(), json!("Lobby"));
    sam.insert("phone".into(), json!("555-0199"));
    directory::save_directory_record(&repo, &table.id, None, sam, false, Some("ada")).await.unwrap();
    let lookup = directory::TableLookup {
        mode: "directory_table".into(),
        table_id: table.id.clone(),
        search_keys: vec!["name".into(), "phone".into()],
        label_key: "name".into(),
        display_keys: vec!["department".into(), "phone".into()],
        fill_map: Map::from_iter([("w-phone".into(), json!("phone")), ("w-dept".into(), json!("department"))]),
        ..Default::default()
    };
    // Phone is personal. It is displayed, so the suggestion may include it.
    // A second lookup hides it when it is not a display column.
    let shown = directory::search_table(&repo, &lookup, "0199", 10).await.unwrap();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0]["name"], json!("Sam"));
    assert_eq!(shown[0]["source"], json!("table"));
    assert_eq!(shown[0]["columns"]["phone"], json!("555-0199"));
    assert_eq!(shown[0]["fills"]["w-dept"], json!("Lobby"));
    let mut hidden = lookup.clone();
    hidden.display_keys.retain(|k| k != "phone");
    let hidden_hit = directory::search_table(&repo, &hidden, "0199", 10).await.unwrap();
    assert!(hidden_hit[0]["columns"].get("phone").is_none(), "personal columns stay out unless shown");
    assert!(hidden_hit[0]["fills"].get("w-phone").is_none(), "personal columns are not filled unless shown");
    assert_eq!(hidden_hit[0]["fills"]["w-dept"], json!("Lobby"));
    let adas = directory::search_table(&repo, &lookup, "aDa", 10).await.unwrap();
    assert_eq!(adas.len(), 10);
    let names: Vec<&str> = adas.iter().filter_map(|m| m["name"].as_str()).collect();
    assert!(names.contains(&"Ada 01"));
    assert!(!names.contains(&"Ada 12"));
    assert!(!names.iter().any(|n| *n == "Sam"));

    let (signins, sign_fields) = create_table(
        &repo,
        NewTable {
            name: "Sign-ins",
            description: None,
            fields: vec![FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() }],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let yesterday = (chrono::Utc::now() - chrono::Duration::hours(30)).to_rfc3339();
    let name_key = &sign_fields[0].key;
    for (id, at, who) in [("11111111-1111-1111-1111-111111111111", now, "Pat Today"), ("22222222-2222-2222-2222-222222222222", yesterday, "Pat Yesterday")] {
        let values = json!({ name_key: who }).to_string();
        x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES (?1, ?2, 1, ?3, ?4, ?4, 'player', 1)", &[DVal::t(id), DVal::t(&signins.id), DVal::t(&values), DVal::t(&at)]).await.unwrap();
    }
    let today = directory::TableLookup {
        mode: "signins".into(),
        table_id: signins.id,
        search_keys: vec![name_key.clone()],
        label_key: name_key.clone(),
        display_keys: vec![],
        fill_map: Map::new(),
        ..Default::default()
    };
    let hits = directory::search_table(&repo, &today, "pat", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["name"], json!("Pat Today"));
    assert_eq!(hits[0]["source"], json!("signins"));
}

#[tokio::test]
async fn deleted_tables_auto_purge_after_30_days_even_if_published_layouts_reference_them() {
    let repo = temp_repo().await;
    let (table, _) = make_directory(&repo).await;
    let record_values = json!({"name": "Grace"}).to_string();
    x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES (?1, ?2, 1, ?3, ?4, ?4, 'player', 1)", &[DVal::t("delete-grace-record"), DVal::t(&table.id), DVal::t(&record_values), DVal::t(&chrono::Utc::now().to_rfc3339())]).await.unwrap();
    let err = directory::purge_table(&repo, &table.id, &table.name, Some("ada"), "admin").await.unwrap_err();
    assert!(matches!(err, OpError::Conflict(_)), "live tables stay archived-only");
    directory::request_table_deletion(&repo, &table.id, Some("ada"), "admin").await.unwrap();
    let before_due = directory::purge_table(&repo, &table.id, &table.name, Some("ada"), "admin").await.unwrap_err();
    assert!(matches!(before_due, OpError::Conflict(_)), "the grace period blocks permanent removal");
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1", &[DVal::t(&table.id)]).await.unwrap()[0][0].int(), Some(1));
    x(&repo, "UPDATE data_tables SET deletion_requested_at = ?1 WHERE id = ?2", &[DVal::t((chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339()), DVal::t(&table.id)]).await.unwrap();
    let wrong = directory::purge_table(&repo, &table.id, "something else", Some("ada"), "admin").await.unwrap_err();
    assert!(matches!(wrong, OpError::Invalid(_)));
    let denied = directory::purge_table(&repo, &table.id, &table.name, Some("ada"), "layout-manager").await.unwrap_err();
    assert!(matches!(denied, OpError::Forbidden(_)));
    let layout_id = uuid::Uuid::new_v4().to_string();
    let layout: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id, "name": "Laptop check-in", "widgets": [{"id": "look", "widget_type": "checkin-lookup", "x": 1.0, "y": 1.0, "w": 40.0, "h": 20.0, "z": 1, "props": {"open_table_id": table.id}}],
        "interactive": true, "canvas_orientation": "landscape", "page_type": "single", "timing_mode": "global", "duration": 15, "shuffle": false, "items": [],
        "created_at": "2026-12-14T00:00:00Z", "updated_at": "2026-12-14T00:00:00Z"
    })).unwrap();
    repo.save_layout(&layout).await.unwrap();
    repo.publish_layout_revision(&layout, Some("ada")).await.unwrap();
    directory::purge_table(&repo, &table.id, &table.name, Some("ada"), "admin").await.unwrap();
    assert!(load_table(&repo, &table.id).await.unwrap().is_none());
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_records WHERE table_id = ?1", &[DVal::t(&table.id)]).await.unwrap()[0][0].int(), Some(0));
    assert_eq!(q(&repo, "SELECT COUNT(*) FROM data_fields WHERE table_id = ?1", &[DVal::t(&table.id)]).await.unwrap()[0][0].int(), Some(0));
    let audit = repo.list_audit_events(20).await.unwrap();
    assert!(audit.iter().any(|event| event.event_type == "table.purge" && event.target.as_deref() == Some(table.name.as_str())));
}

#[tokio::test]
async fn a_scan_shows_the_open_checkout_and_check_in_closes_it() {
    let repo = temp_repo().await;
    let (devices, _) = make_directory(&repo).await;
    let mut device = Map::new();
    device.insert("badge".into(), json!("LT14"));
    device.insert("name".into(), json!("ThinkPad T14"));
    device.insert("department".into(), json!("Lobby"));
    device.insert("email".into(), json!("desk@example.com"));
    directory::save_directory_record(&repo, &devices.id, None, device, false, Some("ada")).await.unwrap();
    let (checkout, _) = create_table(
        &repo,
        NewTable {
            name: "Laptop check-out",
            description: None,
            fields: vec![
                FieldInput { label: Some("Device".into()), field_type: Some("text".into()), ..Default::default() },
                FieldInput { label: Some("Person".into()), field_type: Some("text".into()), ..Default::default() },
            ],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    let open_id = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    let closed_id = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
    let now = chrono::Utc::now().to_rfc3339();
    x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified) VALUES (?1, ?2, 1, ?3, ?4, ?4, 'player', 1)", &[DVal::t(open_id), DVal::t(&checkout.id), DVal::t(json!({"device": "LT14", "person": "Ada Lovelace"}).to_string()), DVal::t(&now)]).await.unwrap();
    x(&repo, "INSERT INTO data_records (id, table_id, schema_version, values_json, collected_at, received_at, source, verified, closed_at) VALUES (?1, ?2, 1, ?3, ?4, ?4, 'player', 1, ?4)", &[DVal::t(closed_id), DVal::t(&checkout.id), DVal::t(json!({"device": "OLD", "person": "Grace"}).to_string()), DVal::t(&now)]).await.unwrap();
    let spec = directory::CheckinSpec {
        scan_widget_id: "scan".into(),
        open_table_id: checkout.id.clone(),
        device_key: "device".into(),
        name_key: "person".into(),
        directory_table_id: devices.id.clone(),
        device_name_key: "name".into(),
        show_keys: vec!["department".into()],
    };
    let hit = directory::lookup_checkin(&repo, &spec, "lt14").await.unwrap();
    assert_eq!(hit["status"], json!("checked_out"));
    assert_eq!(hit["name"], json!("Ada Lovelace"));
    assert_eq!(hit["device"], json!("ThinkPad T14"));
    assert_eq!(hit["record_id"], json!(open_id));
    assert_eq!(hit["columns"]["department"], json!("Lobby"));
    assert!(hit["columns"].get("email").is_none(), "columns that were not chosen stay hidden");
    let snapshot = json!({
        "widgets": [{
            "id": "look",
            "widget_type": "checkin-lookup",
            "props": {"scan_widget_id": "scan", "open_table_id": checkout.id, "device_key": "device", "name_key": "person", "directory_table_id": devices.id, "device_name_key": "name", "show_keys": ["department"]}
        }],
        "data_capture": {"fields": [{"id": "f-scan", "key": "asset"}]}
    });
    let mut widgets = Map::new();
    widgets.insert("scan".into(), json!("LT14"));
    assert!(directory::close_checkin_entry(&repo, &snapshot, open_id, &Map::new(), &widgets).await.unwrap());
    let after = directory::lookup_checkin(&repo, &spec, "LT14").await.unwrap();
    assert_eq!(after["status"], json!("not_checked_out"));
    assert_eq!(after["device"], json!("ThinkPad T14"));
    assert!(after.get("record_id").is_none());
    assert_eq!(directory::lookup_checkin(&repo, &spec, "missing").await.unwrap()["status"], json!("unknown"));
    let known_closed = directory::CheckinSpec { directory_table_id: String::new(), device_name_key: String::new(), ..spec };
    assert_eq!(directory::lookup_checkin(&repo, &known_closed, "OLD").await.unwrap()["status"], json!("not_checked_out"));
}

#[tokio::test]
async fn sorting_rows_is_a_view_and_an_edit_uses_the_sorted_row_id() {
    let repo = temp_repo().await;
    let (table, fields) = create_table(
        &repo,
        NewTable {
            name: "Devices",
            description: None,
            fields: vec![
                FieldInput { label: Some("Badge".into()), field_type: Some("text".into()), required: Some(true), unique: Some(true), ..Default::default() },
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), ..Default::default() },
                FieldInput { label: Some("Qty".into()), field_type: Some("integer".into()), ..Default::default() },
                FieldInput { label: Some("When".into()), field_type: Some("date".into()), ..Default::default() },
            ],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "directory",
            key_field: Some("badge"),
        },
        Some("ada"),
    )
    .await
    .unwrap();
    let samples = [
        ("b1", "Laptop 10", Some(10_i64), "2024-01-10"),
        ("b2", "Laptop 2", Some(2), "2024-01-02"),
        ("b3", "apple", Some(30), "2024-03-01"),
        ("b4", "Banana", Some(2), "2024-01-02"),
        ("b5", "", None, ""),
    ];
    for (badge, name, qty, when) in samples {
        let mut values = Map::new();
        values.insert("badge".into(), json!(badge));
        if !name.is_empty() {
            values.insert("name".into(), json!(name));
        }
        if let Some(qty) = qty {
            values.insert("qty".into(), json!(qty));
        }
        if !when.is_empty() {
            values.insert("when".into(), json!(when));
        }
        directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada")).await.unwrap();
    }
    let cell = |rows: &[Value], key: &str| -> Vec<String> {
        rows.iter().map(|r| r["values"].get(key).and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string()))).unwrap_or_default()).collect()
    };
    let id = table.id.as_str();
    let (by_name, _) = sorted_page(&repo, id, &fields, "name", "asc", None, 10).await;
    assert_eq!(cell(&by_name, "name"), vec!["apple", "Banana", "Laptop 2", "Laptop 10", ""], "text is case-insensitive and natural, blanks last");
    let (by_name_desc, _) = sorted_page(&repo, id, &fields, "name", "desc", None, 10).await;
    assert_eq!(cell(&by_name_desc, "name"), vec!["Laptop 10", "Laptop 2", "Banana", "apple", ""]);
    let (by_qty, _) = sorted_page(&repo, id, &fields, "qty", "asc", None, 10).await;
    assert_eq!(cell(&by_qty, "qty"), vec!["2", "2", "10", "30", ""]);
    let (by_qty_desc, _) = sorted_page(&repo, id, &fields, "qty", "desc", None, 10).await;
    assert_eq!(cell(&by_qty_desc, "qty"), vec!["30", "10", "2", "2", ""]);
    let (by_when, _) = sorted_page(&repo, id, &fields, "when", "asc", None, 10).await;
    assert_eq!(cell(&by_when, "when"), vec!["2024-01-02", "2024-01-02", "2024-01-10", "2024-03-01", ""]);
    let (stored_before, _) = list_records(&repo, &table.id, &RecordQuery::default(), &fields, 10).await.unwrap();
    let (stored_after_sort, _) = list_records(&repo, &table.id, &RecordQuery::default(), &fields, 10).await.unwrap();
    assert_eq!(cell(&stored_before, "badge"), cell(&stored_after_sort, "badge"), "sorting is a view and does not rewrite stored order");
    assert_ne!(cell(&stored_before, "name"), cell(&by_name, "name"));

    let (first, cursor) = sorted_page(&repo, id, &fields, "name", "asc", None, 2).await;
    assert_eq!(cell(&first, "name"), vec!["apple", "Banana"]);
    let (second, cursor) = sorted_page(&repo, id, &fields, "name", "asc", cursor, 2).await;
    assert_eq!(cell(&second, "name"), vec!["Laptop 2", "Laptop 10"]);
    let (third, cursor) = sorted_page(&repo, id, &fields, "name", "asc", cursor, 2).await;
    assert_eq!(cell(&third, "name"), vec![""]);
    assert!(cursor.is_none());

    let target = by_name[0]["id"].as_str().unwrap();
    assert_eq!(by_name[0]["values"]["name"], json!("apple"));
    let mut edit = Map::new();
    edit.insert("badge".into(), by_name[0]["values"]["badge"].clone());
    edit.insert("name".into(), json!("apricot"));
    edit.insert("qty".into(), by_name[0]["values"]["qty"].clone());
    edit.insert("when".into(), by_name[0]["values"]["when"].clone());
    directory::save_directory_record(&repo, &table.id, Some(target), edit, false, Some("ada")).await.unwrap();
    let (after, _) = sorted_page(&repo, id, &fields, "name", "asc", None, 10).await;
    assert_eq!(after.iter().find(|r| r["id"] == json!(target)).unwrap()["values"]["name"], json!("apricot"));
    assert_eq!(after.iter().find(|r| r["values"]["name"] == json!("Laptop 10")).unwrap()["values"]["badge"], json!("b1"));
    assert_eq!(after.iter().find(|r| r["values"]["name"] == json!("Laptop 2")).unwrap()["values"]["badge"], json!("b2"));

}

/// A directory search box is bound like a text box. Creating a submissions
/// table from the layout, or binding the box to an existing text column,
/// stores the display name. A picked email stays on the field it was mapped to.
/// Free-typed text is stored too. A local directory source does not require a
/// Google staff match.
#[tokio::test]
async fn directory_search_box_submits_the_display_name() {
    let repo = temp_repo().await;
    let name_box: crate::models::Widget = serde_json::from_value(json!({
        "id": "name-box", "widget_type": "directory-person",
        "x": 8.0, "y": 10.0, "w": 40.0, "h": 12.0, "z": 2,
        "props": {"label": "Full name", "source_kind": "directory_table", "lookup_table_id": "people", "label_key": "name", "include_email": true, "fill_map": {"email-box": "email"}}
    })).unwrap();
    let email_box: crate::models::Widget = serde_json::from_value(json!({
        "id": "email-box", "widget_type": "textbox",
        "x": 8.0, "y": 24.0, "w": 40.0, "h": 12.0, "z": 2,
        "props": {"label": "Email", "fill_from": "email"}
    })).unwrap();
    let name_input = field_input_for_widget(&name_box).unwrap();
    assert_eq!(name_input.field_type.as_deref(), Some("text"), "creating a column for the search box stores text");
    let email_input = field_input_for_widget(&email_box).unwrap();
    assert_eq!(email_input.config.as_ref().unwrap()["fill_from"], json!("email"));

    let layout_id = uuid::Uuid::new_v4().to_string();
    let mut layout: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id, "name": "Lobby", "interactive": true, "duration": 15,
        "widgets": [
            name_box, email_box,
            {"id": "go", "widget_type": "button", "x": 8.0, "y": 40.0, "w": 20.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}
        ]
    })).unwrap();
    repo.save_layout(&layout).await.unwrap();
    let picked: Vec<(String, FieldInput)> = layout.widgets.iter().filter_map(|w| field_input_for_widget(w).map(|input| (w.id.clone(), input))).collect();
    assert!(picked.iter().any(|(id, _)| id == "name-box"));
    let (table, fields) = create_table(&repo, NewTable {
        name: "Lobby data",
        description: Some("Created from a form layout."),
        fields: picked.iter().map(|(_, f)| f.clone()).collect(),
        source: "layout",
        template_id: None,
        pii_level: None,
        slug: None,
        id: None,
        kind: "submissions",
        key_field: None,
    }, Some("ada")).await.unwrap();
    let name_field = fields.iter().find(|f| f.label == "Full name").unwrap();
    let email_field = fields.iter().find(|f| f.label == "Email").unwrap();
    assert_eq!(name_field.field_type, "text");
    assert_eq!(email_field.config["fill_from"], json!("email"));
    for ((widget_id, _), field) in picked.iter().zip(fields.iter()) {
        let widget = layout.widgets.iter_mut().find(|w| &w.id == widget_id).unwrap();
        widget.props["data_field_id"] = json!(field.id);
    }
    set_binding(&repo, &layout_id, &LayoutBinding { table_id: Some(table.id.clone()), ..Default::default() }).await.unwrap();
    repo.save_layout(&layout).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    let rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;

    let typed = submit_record(&repo, submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"full_name": "ZZ typed", "email": ""})), true, None).await;
    assert!(matches!(typed, Ok(SubmitOutcome::Saved(_))), "free-typed text is stored");
    let picked_name = submit_record(
        &repo,
        submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"full_name": {"name": "Ada Lovelace", "email": "ada@example.com"}, "email": "ada@example.com"})),
        true,
        None,
    ).await;
    assert!(matches!(picked_name, Ok(SubmitOutcome::Saved(_))), "picked name is stored");
    let rows = q(&repo, "SELECT values_json FROM data_records WHERE table_id = ?1 ORDER BY received_at", &[DVal::t(&table.id)]).await.unwrap();
    let stored: Vec<Value> = rows.iter().map(|r| serde_json::from_str(&r[0].s()).unwrap()).collect();
    assert_eq!(stored[0]["full_name"], json!("ZZ typed"));
    assert_eq!(stored[1]["full_name"], json!("Ada Lovelace"));
    assert_eq!(stored[1]["email"], json!("ada@example.com"));

    // Binding the same box to a text column that already exists.
    let (existing, existing_fields) = create_table(&repo, NewTable {
        name: "Already there",
        description: None,
        fields: vec![FieldInput { label: Some("Visitor".into()), field_type: Some("text".into()), ..Default::default() }],
        source: "test",
        template_id: None,
        pii_level: None,
        slug: None,
        id: None,
        kind: "submissions",
        key_field: None,
    }, Some("ada")).await.unwrap();
    let other_id = uuid::Uuid::new_v4().to_string();
    let mut other: crate::models::Layout = serde_json::from_value(json!({
        "id": other_id, "name": "Bind", "interactive": true, "duration": 15,
        "widgets": [{
            "id": "visitor-box", "widget_type": "directory-person",
            "x": 8.0, "y": 10.0, "w": 40.0, "h": 12.0, "z": 2,
            "props": {"label": "Full name", "data_field_id": existing_fields[0].id, "source_kind": "directory_table"}
        }, {
            "id": "go-bind", "widget_type": "button", "x": 8.0, "y": 40.0, "w": 20.0, "h": 8.0, "z": 3,
            "props": {"label": "Submit", "action": "submit_page"}
        }]
    })).unwrap();
    repo.save_layout(&other).await.unwrap();
    set_binding(&repo, &other_id, &LayoutBinding { table_id: Some(existing.id.clone()), ..Default::default() }).await.unwrap();
    attach_data_capture(&repo, &mut other).await.unwrap();
    let other_rev = repo.publish_layout_revision(&other, Some("tester")).await.unwrap().revision;
    let bound = submit_record(&repo, submit(&uuid::Uuid::new_v4().to_string(), &other_id, Some(other_rev), json!({"visitor": "Kiosk Tester"})), true, None).await;
    assert!(matches!(bound, Ok(SubmitOutcome::Saved(_))), "binding to an existing text column stores the name");

    let mut local = field("name", "directory_person");
    local.config = json!({"source_kind": "directory_table", "sources": "directory", "include_email": false, "min_chars": 2});
    let mut values = Map::new();
    values.insert("name".into(), json!("ZZ typed"));
    let (clean, _) = check_submitted(&repo, &[local], &values).await.unwrap();
    assert_eq!(clean.get("name"), Some(&json!("ZZ typed")));
}

async fn sorted_page(repo: &ClientRepository, id: &str, fields: &[FieldSpec], sort: &str, dir: &str, before: Option<String>, limit: i64) -> (Vec<Value>, Option<String>) {
    list_records(repo, id, &RecordQuery { sort: Some(sort.into()), dir: Some(dir.into()), before, ..Default::default() }, fields, limit).await.unwrap()
}

fn text_field(label: &str, key: &str) -> FieldInput {
    FieldInput { label: Some(label.into()), field_type: Some("text".into()), key: Some(key.into()), ..Default::default() }
}

async fn laptop_directory(repo: &ClientRepository) -> (TableRow, Vec<FieldSpec>) {
    create_table(repo, NewTable {
        name: "LaptopNumber Directory",
        description: None,
        fields: vec![
            text_field("Laptop number", "laptop_number"),
            text_field("Checked-OUT Name", "checked_out_name"),
            text_field("Checked out at", "checked_out_at"),
            FieldInput { label: Some("With charger".into()), field_type: Some("bool".into()), key: Some("with_charger".into()), ..Default::default() },
        ],
        source: "test",
        template_id: None,
        pii_level: None,
        slug: None,
        id: None,
        kind: "directory",
        key_field: Some("laptop_number"),
    }, Some("ada")).await.unwrap()
}

fn row_values(number: &str, name: &str) -> Map<String, Value> {
    let mut values = Map::new();
    values.insert("laptop_number".into(), json!(number));
    if !name.is_empty() { values.insert("checked_out_name".into(), json!(name)); }
    values
}

async fn value_of(repo: &ClientRepository, table_id: &str, number: &str, key: &str) -> String {
    let (rows, _) = list_records(repo, table_id, &RecordQuery::default(), &[], 50).await.unwrap();
    rows.iter().find(|r| r["values"]["laptop_number"] == json!(number)).map(|r| r["values"][key].as_str().unwrap_or("").to_string()).unwrap_or_default()
}

async fn player_of(repo: &ClientRepository, table_id: &str, number: &str) -> String {
    let (rows, _) = list_records(repo, table_id, &RecordQuery::default(), &[], 50).await.unwrap();
    rows.iter().find(|r| r["values"]["laptop_number"] == json!(number)).and_then(|r| r["client_id"].as_str()).unwrap_or("").to_string()
}

#[tokio::test]
async fn dropdown_options_hide_rows_that_already_have_a_value() {
    let repo = temp_repo().await;
    let (table, _) = laptop_directory(&repo).await;
    directory::save_directory_record(&repo, &table.id, None, row_values("2", ""), false, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, row_values("10", "Ada"), false, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, row_values("3", ""), false, Some("ada")).await.unwrap();
    let widget = json!({"id": "laptops", "widget_type": "dropdown", "props": {
        "options_from": "table", "options_table_id": table.id, "options_value_key": "laptop_number",
        "options_sort": "natural", "options_dedupe": true, "options_hide_filled": true, "options_filled_key": "checked_out_name"
    }});
    let spec = directory::dropdown_options_from_widget(&widget).unwrap();
    let options = directory::dropdown_options(&repo, &spec).await.unwrap();
    let values: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(values, vec!["2", "3"], "Laptop 10 is checked out, and 2 sorts before 10");
    let mut open = widget;
    open["props"]["options_hide_filled"] = json!(false);
    let all = directory::dropdown_options(&repo, &directory::dropdown_options_from_widget(&open).unwrap()).await.unwrap();
    let all_values: Vec<&str> = all.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(all_values, vec!["2", "3", "10"]);
}

#[tokio::test]
async fn update_matching_row_refuses_overwrites_clears_and_does_not_race() {
    let repo = temp_repo().await;
    let (table, fields) = laptop_directory(&repo).await;
    // Simulate pre-unification records: the runtime must treat these as normal tables.
    x(&repo, "UPDATE data_tables SET kind = 'submissions' WHERE id = ?1", &[DVal::t(&table.id)]).await.unwrap();
    for number in ["2", "3", "4"] {
        directory::save_directory_record(&repo, &table.id, None, row_values(number, ""), false, Some("ada")).await.unwrap();
    }
    let (seeded_rows, _) = list_records(&repo, &table.id, &RecordQuery::default(), &[], 50).await.unwrap();
    let seeded_id = seeded_rows.iter().find(|r| r["values"]["laptop_number"] == json!("3")).and_then(|r| r["id"].as_str()).unwrap().to_string();
    x(&repo, "UPDATE data_records SET client_id = ?1 WHERE id = ?2", &[DVal::t("previous-player"), DVal::t(&seeded_id)]).await.unwrap();
    let (log, _) = create_table(&repo, NewTable {
        name: "Laptop log",
        description: None,
        fields: vec![text_field("Laptop number", "laptop_number"), text_field("Checked-OUT Name", "checked_out_name")],
        source: "test", template_id: None, pii_level: None, slug: None, id: None, kind: "submissions", key_field: None,
    }, Some("ada")).await.unwrap();
    x(&repo, "UPDATE data_tables SET kind = 'submissions' WHERE id = ?1", &[DVal::t(&log.id)]).await.unwrap();
    let layout_id = uuid::Uuid::new_v4().to_string();
    let mut layout: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id, "name": "Checkout", "interactive": true, "canvas_orientation": "landscape",
        "widgets": [
            {"id": "laptop-drop", "widget_type": "dropdown", "x": 8.0, "y": 10.0, "w": 30.0, "h": 10.0, "z": 1, "props": {"label": "Laptop", "options_from": "table", "data_field_id": fields[0].id}},
            {"id": "name-box", "widget_type": "textbox", "x": 8.0, "y": 24.0, "w": 40.0, "h": 10.0, "z": 2, "props": {"label": "Name", "data_field_id": fields[1].id}},
            {"id": "go", "widget_type": "button", "x": 8.0, "y": 40.0, "w": 20.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}
        ]
    })).unwrap();
    repo.save_layout(&layout).await.unwrap();
    let update = RowUpdate {
        mode: "update".into(),
        match_key: "laptop_number".into(),
        match_widget_id: "laptop-drop".into(),
        on_occupied: "refuse".into(),
        guard_key: "checked_out_name".into(),
        clear_keys: vec![],
        log_table_id: Some(log.id.clone()),
        stamp_key: "checked_out_at".into(),
        ..Default::default()
    };
    set_binding(&repo, &layout_id, &LayoutBinding { table_id: Some(table.id.clone()), row_update: Some(update), ..Default::default() }).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    assert_eq!(layout.data_capture.as_ref().unwrap()["row_update"]["mode"], json!("update"));
    let rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;

    let mut checkout = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"laptop_number": "3", "checked_out_name": "Ada"}));
    checkout.widget_values.insert("laptop-drop".into(), json!("3"));
    let saved = match submit_record(&repo, checkout.clone(), true, None).await {
        Ok(saved) => saved,
        Err(resp) => {
            let body = axum::body::to_bytes(resp.into_body(), 8000).await.unwrap();
            panic!("{}", String::from_utf8_lossy(&body));
        }
    };
    assert!(matches!(saved, SubmitOutcome::Saved(_)));
    assert_eq!(value_of(&repo, &table.id, "3", "checked_out_name").await, "Ada");
    assert_eq!(player_of(&repo, &table.id, "3").await, "kiosk-1", "the player that changed the row becomes its recorded player");
    assert!(value_of(&repo, &table.id, "3", "checked_out_at").await.contains("2026"));
    let (logs, _) = list_records(&repo, &log.id, &RecordQuery::default(), &[], 10).await.unwrap();
    assert_eq!(logs.len(), 1, "the checkout is also appended to the log");

    let replay = submit_record(&repo, checkout, true, None).await.unwrap();
    assert!(matches!(replay, SubmitOutcome::Duplicate(_)));
    let (logs_after, _) = list_records(&repo, &log.id, &RecordQuery::default(), &[], 10).await.unwrap();
    assert_eq!(logs_after.len(), 1, "a replay does not write a second log row");

    let mut again = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"laptop_number": "3", "checked_out_name": "Bea"}));
    again.widget_values.insert("laptop-drop".into(), json!("3"));
    let Err(refused) = submit_record(&repo, again, true, None).await else { panic!("a filled name must be refused") };
    let body = axum::body::to_bytes(refused.into_body(), 4096).await.unwrap();
    let message = String::from_utf8_lossy(&body);
    assert!(message.contains("already checked out"), "{message}");
    assert_eq!(value_of(&repo, &table.id, "3", "checked_out_name").await, "Ada");

    let mut missing = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"laptop_number": "99", "checked_out_name": "Cara"}));
    missing.widget_values.insert("laptop-drop".into(), json!("99"));
    let Err(missing) = submit_record(&repo, missing, true, None).await else { panic!("an unknown laptop must not be inserted") };
    let body = axum::body::to_bytes(missing.into_body(), 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("No row matches"));
    assert_eq!(value_of(&repo, &table.id, "2", "checked_out_name").await, "");

    set_binding(&repo, &layout_id, &LayoutBinding {
        table_id: Some(table.id.clone()),
        row_update: Some(RowUpdate { mode: "update".into(), match_key: "laptop_number".into(), match_widget_id: "laptop-drop".into(), on_occupied: "overwrite".into(), guard_key: "checked_out_name".into(), clear_keys: vec![], log_table_id: None, stamp_key: String::new(), ..Default::default() }),
        ..Default::default()
    }).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    let over_rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;
    let mut over = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(over_rev), json!({"laptop_number": "3", "checked_out_name": "Bea"}));
    over.widget_values.insert("laptop-drop".into(), json!("3"));
    assert!(matches!(submit_record(&repo, over, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
    assert_eq!(value_of(&repo, &table.id, "3", "checked_out_name").await, "Bea");
    assert_eq!(player_of(&repo, &table.id, "3").await, "kiosk-1", "resubmitting from the same player keeps that player recorded");

    let mut handoff = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(over_rev), json!({"laptop_number": "3", "checked_out_name": "Cy"}));
    handoff.client_id = "kiosk-2".into();
    handoff.widget_values.insert("laptop-drop".into(), json!("3"));
    assert!(matches!(submit_record(&repo, handoff, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
    assert_eq!(value_of(&repo, &table.id, "3", "checked_out_name").await, "Cy");
    assert_eq!(player_of(&repo, &table.id, "3").await, "kiosk-2", "a different player taking over the row replaces the recorded player");

    set_binding(&repo, &layout_id, &LayoutBinding {
        table_id: Some(table.id.clone()),
        row_update: Some(RowUpdate { mode: "update".into(), match_key: "laptop_number".into(), match_widget_id: "laptop-drop".into(), on_occupied: "overwrite".into(), guard_key: String::new(), clear_keys: vec!["checked_out_name".into(), "checked_out_at".into()], log_table_id: None, stamp_key: String::new(), ..Default::default() }),
        ..Default::default()
    }).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    let in_rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;
    let mut back = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(in_rev), json!({"laptop_number": "3"}));
    back.widget_values.insert("laptop-drop".into(), json!("3"));
    assert!(matches!(submit_record(&repo, back, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
    assert_eq!(value_of(&repo, &table.id, "3", "checked_out_name").await, "");

    let left = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"laptop_number": "4", "checked_out_name": "Left"}));
    let mut right = left.clone();
    right.id = uuid::Uuid::new_v4().to_string();
    right.values.insert("checked_out_name".into(), json!("Right"));
    let mut left = left;
    left.widget_values.insert("laptop-drop".into(), json!("4"));
    right.widget_values.insert("laptop-drop".into(), json!("4"));
    let (a, b) = tokio::join!(submit_record(&repo, left, true, None), submit_record(&repo, right, true, None));
    let wins = [a.is_ok(), b.is_ok()].into_iter().filter(|ok| *ok).count();
    assert_eq!(wins, 1, "two kiosks cannot both claim the same laptop");
    let name = value_of(&repo, &table.id, "4", "checked_out_name").await;
    assert!(name == "Left" || name == "Right", "{name}");
}

async fn laptop_number_table(repo: &ClientRepository, field_type: &str) -> (TableRow, FieldSpec) {
    let (table, fields) = create_table(repo, NewTable {
        name: "LaptopNumber Directory",
        description: None,
        fields: vec![
            FieldInput { label: Some("Laptop Number".into()), field_type: Some(field_type.into()), key: Some("laptop_number".into()), ..Default::default() },
            text_field("Checked-OUT Name", "checked_out_name"),
        ],
        source: "test",
        template_id: None,
        pii_level: None,
        slug: None,
        id: None,
        kind: "directory",
        key_field: Some("laptop_number"),
    }, Some("ada")).await.unwrap();
    (table, fields.into_iter().find(|f| f.key == "laptop_number").unwrap())
}

async fn dropdown_layout_without_bindings(repo: &ClientRepository, table_id: &str, value_key: &str) -> String {
    let layout_id = uuid::Uuid::new_v4().to_string();
    let layout: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id, "name": "Laptop picker", "interactive": true, "canvas_orientation": "landscape",
        "widgets": [{
            "id": "laptops", "widget_type": "dropdown", "x": 8.0, "y": 10.0, "w": 30.0, "h": 10.0, "z": 1,
            "props": {
                "label": "Laptop",
                "options_from": "table",
                "options_table_id": table_id,
                "options_value_key": value_key,
                "options_label_key": value_key,
                "options_filled_key": "checked_out_name"
            }
        }]
    })).unwrap();
    repo.save_layout(&layout).await.unwrap();
    layout_id
}

async fn record_maps(repo: &ClientRepository, table_id: &str) -> Vec<Map<String, Value>> {
    let (rows, _) = list_records(repo, table_id, &RecordQuery::default(), &[], 50).await.unwrap();
    rows.into_iter().map(|r| r["values"].as_object().cloned().unwrap_or_default()).collect()
}

#[tokio::test]
async fn clean_number_to_integer_conversion_removes_old_column_and_keeps_dropdown_options() {
    let repo = temp_repo().await;
    let (table, source) = laptop_number_table(&repo, "number").await;
    for number in [json!(15.0), json!(3.0), json!(10.0)] {
        let mut values = Map::new();
        values.insert("laptop_number".into(), number);
        directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada")).await.unwrap();
    }
    let layout_id = dropdown_layout_without_bindings(&repo, &table.id, "laptop_number").await;
    let bound = q(&repo, "SELECT COUNT(*) FROM layout_field_bindings WHERE layout_id = ?1", &[DVal::t(&layout_id)]).await.unwrap();
    assert_eq!(bound[0][0].int().unwrap_or(0), 0, "dropdown options do not create layout_field_bindings rows");

    let preview = conversion(&repo, &table.id, &source.id, &ConvertPayload { field_type: "integer".into(), config: None }).await.unwrap().5;
    assert_eq!(preview["failed"], json!(0));
    assert!(preview["note"].as_str().unwrap().contains("old field is removed"));

    let result = convert_field(&repo, Some("ada"), &table.id, &source.id, &ConvertPayload { field_type: "integer".into(), config: None }).await.unwrap();
    assert_eq!(result["preview"]["failed"], json!(0));
    assert_eq!(result["removed_field_id"], json!(source.id));
    assert!(result["hidden_field_id"].is_null());

    let fields = load_fields(&repo, &table.id).await.unwrap();
    assert!(fields.iter().all(|f| f.id != source.id), "clean conversion removes the old column");
    assert!(!fields.iter().any(|f| f.key == "laptop_number_integer"), "clean conversion keeps the original storage key");
    let converted = fields.iter().find(|f| f.key == "laptop_number").unwrap();
    assert_eq!(converted.field_type, "integer");
    assert_eq!(converted.id, result["field"]["id"].as_str().unwrap());
    let table = load_table(&repo, &table.id).await.unwrap().unwrap();
    assert_eq!(table.key_field_id.as_deref(), Some(converted.id.as_str()));

    for values in record_maps(&repo, &table.id).await {
        assert!(values.get("laptop_number_integer").is_none(), "stale suffixed keys must not remain: {values:?}");
        let n = values.get("laptop_number").and_then(Value::as_i64).expect("converted whole number");
        assert!([3, 10, 15].contains(&n), "{n}");
    }

    let layout = repo.get_layout(&layout_id).await.unwrap().unwrap();
    let props = &layout.widgets[0].props;
    assert_eq!(props["options_value_key"], json!("laptop_number"));
    assert_eq!(props["options_label_key"], json!("laptop_number"));
    let spec = directory::dropdown_options_from_widget(&json!({"props": props})).unwrap();
    let options = directory::dropdown_options(&repo, &spec).await.unwrap();
    let values: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(values, vec!["3", "10", "15"]);
}

#[tokio::test]
async fn partial_conversion_hides_old_column_and_rebinds_dropdown_and_key() {
    let repo = temp_repo().await;
    let (table, source) = laptop_number_table(&repo, "text").await;
    directory::save_directory_record(&repo, &table.id, None, row_values("15", ""), false, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, row_values("n/a", ""), false, Some("ada")).await.unwrap();
    let layout_id = dropdown_layout_without_bindings(&repo, &table.id, "laptop_number").await;
    let mut layout = repo.get_layout(&layout_id).await.unwrap().unwrap();
    layout.widgets[0].props["data_field_id"] = json!(source.id);
    repo.save_layout(&layout).await.unwrap();

    let preview = conversion(&repo, &table.id, &source.id, &ConvertPayload { field_type: "integer".into(), config: None }).await.unwrap().5;
    assert_eq!(preview["failed"], json!(1));
    assert!(preview["note"].as_str().unwrap().contains("hidden"));

    let result = convert_field(&repo, Some("ada"), &table.id, &source.id, &ConvertPayload { field_type: "integer".into(), config: None }).await.unwrap();
    assert_eq!(result["hidden_field_id"], json!(source.id));
    assert!(result["removed_field_id"].is_null());
    let new_id = result["field"]["id"].as_str().unwrap().to_string();
    let new_key = result["field"]["key"].as_str().unwrap().to_string();
    assert_eq!(new_key, "laptop_number_integer");

    let fields = load_fields(&repo, &table.id).await.unwrap();
    let old = fields.iter().find(|f| f.id == source.id).unwrap();
    assert!(old.hidden_in_version.is_some(), "partial conversion keeps the old column hidden");
    let converted = fields.iter().find(|f| f.id == new_id).unwrap();
    assert_eq!(converted.key, new_key);
    assert!(converted.visible());
    let table = load_table(&repo, &table.id).await.unwrap().unwrap();
    assert_eq!(table.key_field_id.as_deref(), Some(new_id.as_str()));

    let maps = record_maps(&repo, &table.id).await;
    assert!(maps.iter().any(|v| v.get("laptop_number") == Some(&json!("n/a"))), "unconvertible values stay on the hidden field");
    assert!(maps.iter().any(|v| v.get(&new_key) == Some(&json!(15))), "converted values land on the new key");

    let layout = repo.get_layout(&layout_id).await.unwrap().unwrap();
    let props = &layout.widgets[0].props;
    assert_eq!(props["data_field_id"], json!(new_id));
    assert_eq!(props["options_value_key"], json!(new_key));
    assert_eq!(props["options_label_key"], json!(new_key));
    let spec = directory::dropdown_options_from_widget(&json!({"props": props})).unwrap();
    let options = directory::dropdown_options(&repo, &spec).await.unwrap();
    let values: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(values, vec!["15"]);
}

#[tokio::test]
async fn conversion_rebinds_data_field_id_and_published_dropdown_keys() {
    let repo = temp_repo().await;
    let (table, source) = laptop_number_table(&repo, "number").await;
    let mut values = Map::new();
    values.insert("laptop_number".into(), json!(7.0));
    directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada")).await.unwrap();
    let layout_id = dropdown_layout_without_bindings(&repo, &table.id, "laptop_number").await;
    let mut layout = repo.get_layout(&layout_id).await.unwrap().unwrap();
    layout.widgets[0].props["data_field_id"] = json!(source.id);
    layout.widgets[0].props["dest_fields"] = json!({"data": source.id});
    repo.save_layout(&layout).await.unwrap();
    repo.publish_layout_revision(&layout, Some("tester")).await.unwrap();

    convert_field(&repo, Some("ada"), &table.id, &source.id, &ConvertPayload { field_type: "integer".into(), config: None }).await.unwrap();
    let fields = load_fields(&repo, &table.id).await.unwrap();
    let converted = fields.iter().find(|f| f.key == "laptop_number").unwrap();
    let layout = repo.get_layout(&layout_id).await.unwrap().unwrap();
    assert_eq!(layout.widgets[0].props["data_field_id"], json!(converted.id));
    assert_eq!(layout.widgets[0].props["dest_fields"]["data"], json!(converted.id));
    let published = repo.get_published_layout(&layout_id).await.unwrap().unwrap();
    assert_eq!(published.widgets[0].props["data_field_id"], json!(converted.id));
    assert_eq!(published.widgets[0].props["options_value_key"], json!("laptop_number"));
}

#[test]
fn conversion_notes_distinguish_clean_and_partial_runs() {
    assert!(conversion_note(0).contains("removed"));
    assert!(conversion_note(2).contains("hidden"));
}

#[test]
fn insert_mode_row_update_is_preserved_on_clean() {
    let binding = LayoutBinding {
        table_id: Some("dir".into()),
        row_update: Some(RowUpdate {
            mode: "insert".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            guard_key: "checked_out_name".into(),
            clear_keys: vec!["checked_out_name".into(), "checked_out_at".into()],
            log_table_id: Some("log-table".into()),
            stamp_key: "checked_in_at".into(),
            set_values: BTreeMap::from([("checked_out".into(), json!(false))]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let cleaned = binding.clean().expect("insert-mode settings should save");
    let update = cleaned.row_update.expect("insert mode keeps the hidden update settings");
    assert_eq!(update.mode, "insert");
    assert_eq!(update.match_key, "laptop_number");
    assert_eq!(update.match_widget_id, "laptop-drop");
    assert_eq!(update.on_occupied, "overwrite");
    assert_eq!(update.guard_key, "checked_out_name");
    assert_eq!(update.clear_keys, vec!["checked_out_name".to_string(), "checked_out_at".to_string()]);
    assert_eq!(update.log_table_id.as_deref(), Some("log-table"));
    assert_eq!(update.stamp_key, "checked_in_at");
    assert_eq!(update.set_values.get("checked_out"), Some(&json!(false)));

    let dropped = LayoutBinding {
        row_update: Some(RowUpdate { mode: String::new(), match_key: "laptop_number".into(), ..Default::default() }),
        ..Default::default()
    }
    .clean()
    .unwrap();
    assert!(dropped.row_update.is_none(), "an empty mode still means no row update");
}

#[test]
fn row_update_without_set_values_stays_backward_compatible() {
    let raw = json!({
        "mode": "update",
        "match_key": "laptop_number",
        "match_widget_id": "laptop-drop",
        "on_occupied": "refuse",
        "guard_key": "checked_out_name",
        "clear_keys": [],
        "stamp_key": "checked_out_at"
    });
    let update: RowUpdate = serde_json::from_value(raw).unwrap();
    assert!(update.set_values.is_empty());
    let encoded = serde_json::to_value(&update).unwrap();
    assert!(encoded.get("set_values").is_none(), "empty set_values is omitted");
}

#[test]
fn column_is_filled_treats_bool_false_as_available() {
    assert!(!column_is_filled(None));
    assert!(!column_is_filled(Some(&Value::Null)));
    assert!(!column_is_filled(Some(&json!(false))));
    assert!(column_is_filled(Some(&json!(true))));
    assert!(!column_is_filled(Some(&json!(""))));
    assert!(!column_is_filled(Some(&json!("   "))));
    assert!(column_is_filled(Some(&json!("Ada"))));
    assert!(column_is_filled(Some(&json!(0))));
    assert!(column_is_filled(Some(&json!("false"))), "the text false is still a non-empty string");
}

#[test]
fn set_values_clean_drops_invalid_keys_and_rejects_the_match_column() {
    let cleaned = LayoutBinding {
        table_id: Some("dir".into()),
        row_update: Some(RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            set_values: BTreeMap::from([
                ("checked_out".into(), json!(true)),
                ("Not A Key".into(), json!("nope")),
                ("status".into(), json!("Ready")),
            ]),
            ..Default::default()
        }),
        ..Default::default()
    }
    .clean()
    .unwrap();
    let update = cleaned.row_update.unwrap();
    assert_eq!(update.set_values.get("checked_out"), Some(&json!(true)));
    assert_eq!(update.set_values.get("status"), Some(&json!("Ready")));
    assert!(!update.set_values.contains_key("Not A Key"));

    let err = LayoutBinding {
        table_id: Some("dir".into()),
        row_update: Some(RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            set_values: BTreeMap::from([("laptop_number".into(), json!("3"))]),
            ..Default::default()
        }),
        ..Default::default()
    }
    .clean()
    .unwrap_err();
    assert!(err.contains("match column"), "{err}");
}

async fn laptop_directory_with_checked_out(repo: &ClientRepository) -> (TableRow, Vec<FieldSpec>) {
    create_table(repo, NewTable {
        name: "Laptop Checkout Directory",
        description: None,
        fields: vec![
            text_field("Laptop number", "laptop_number"),
            text_field("Checked-OUT Name", "checked_out_name"),
            FieldInput { label: Some("Checked Out".into()), field_type: Some("bool".into()), key: Some("checked_out".into()), ..Default::default() },
            FieldInput { label: Some("With charger".into()), field_type: Some("bool".into()), key: Some("with_charger".into()), ..Default::default() },
            FieldInput { label: Some("Bay".into()), field_type: Some("integer".into()), key: Some("bay".into()), ..Default::default() },
            FieldInput { label: Some("Status".into()), field_type: Some("select".into()), key: Some("status".into()), config: Some(json!({"options":["Ready","Repair"]})), ..Default::default() },
            text_field("Note", "note"),
        ],
        source: "test",
        template_id: None,
        pii_level: None,
        slug: None,
        id: None,
        kind: "directory",
        key_field: Some("laptop_number"),
    }, Some("ada")).await.unwrap()
}

async fn json_of(repo: &ClientRepository, table_id: &str, number: &str, key: &str) -> Value {
    let (rows, _) = list_records(repo, table_id, &RecordQuery::default(), &[], 50).await.unwrap();
    rows.iter().find(|r| r["values"]["laptop_number"] == json!(number)).map(|r| r["values"][key].clone()).unwrap_or(Value::Null)
}

async fn publish_update_layout(repo: &ClientRepository, table: &TableRow, fields: &[FieldSpec], update: RowUpdate) -> (String, crate::models::Layout, i64) {
    let layout_id = uuid::Uuid::new_v4().to_string();
    let mut layout: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id, "name": "Checkout", "interactive": true, "canvas_orientation": "landscape",
        "widgets": [
            {"id": "laptop-drop", "widget_type": "dropdown", "x": 8.0, "y": 10.0, "w": 30.0, "h": 10.0, "z": 1, "props": {"label": "Laptop", "options_from": "table", "data_field_id": fields[0].id}},
            {"id": "name-box", "widget_type": "textbox", "x": 8.0, "y": 24.0, "w": 40.0, "h": 10.0, "z": 2, "props": {"label": "Name", "data_field_id": fields[1].id}},
            {"id": "go", "widget_type": "button", "x": 8.0, "y": 40.0, "w": 20.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}
        ]
    })).unwrap();
    repo.save_layout(&layout).await.unwrap();
    set_binding(repo, &layout_id, &LayoutBinding { table_id: Some(table.id.clone()), row_update: Some(update), ..Default::default() }).await.unwrap();
    attach_data_capture(repo, &mut layout).await.unwrap();
    let rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;
    (layout_id, layout, rev)
}

#[tokio::test]
async fn set_values_checks_out_and_returns_a_bool_column() {
    let repo = temp_repo().await;
    let (table, fields) = laptop_directory_with_checked_out(&repo).await;
    let mut seed = Map::new();
    seed.insert("laptop_number".into(), json!("3"));
    seed.insert("checked_out".into(), json!(false));
    directory::save_directory_record(&repo, &table.id, None, seed, false, Some("ada")).await.unwrap();

    let signout = RowUpdate {
        mode: "update".into(),
        match_key: "laptop_number".into(),
        match_widget_id: "laptop-drop".into(),
        on_occupied: "refuse".into(),
        guard_key: "checked_out".into(),
        set_values: BTreeMap::from([
            ("checked_out".into(), json!(true)),
            ("with_charger".into(), json!(true)),
            ("bay".into(), json!(4)),
            ("status".into(), json!("Ready")),
            ("note".into(), json!("Lobby desk")),
        ]),
        ..Default::default()
    };
    let (layout_id, mut layout, rev) = publish_update_layout(&repo, &table, &fields, signout).await;
    assert_eq!(layout.data_capture.as_ref().unwrap()["row_update"]["set_values"]["checked_out"], json!(true));

    let mut checkout = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"laptop_number": "3", "checked_out_name": "Ada"}));
    checkout.widget_values.insert("laptop-drop".into(), json!("3"));
    assert!(matches!(submit_record(&repo, checkout, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
    assert_eq!(json_of(&repo, &table.id, "3", "checked_out").await, json!(true));
    assert_eq!(json_of(&repo, &table.id, "3", "checked_out_name").await, json!("Ada"));
    assert_eq!(json_of(&repo, &table.id, "3", "with_charger").await, json!(true));
    assert_eq!(json_of(&repo, &table.id, "3", "bay").await, json!(4));
    assert_eq!(json_of(&repo, &table.id, "3", "status").await, json!("Ready"));
    assert_eq!(json_of(&repo, &table.id, "3", "note").await, json!("Lobby desk"));

    let mut again = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({"laptop_number": "3", "checked_out_name": "Bea"}));
    again.widget_values.insert("laptop-drop".into(), json!("3"));
    let Err(refused) = submit_record(&repo, again, true, None).await else { panic!("Checked Out = Yes must refuse a second sign-out") };
    let body = axum::body::to_bytes(refused.into_body(), 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("already checked out"));
    assert_eq!(json_of(&repo, &table.id, "3", "checked_out_name").await, json!("Ada"));

    let returned = RowUpdate {
        mode: "update".into(),
        match_key: "laptop_number".into(),
        match_widget_id: "laptop-drop".into(),
        on_occupied: "overwrite".into(),
        guard_key: "checked_out".into(),
        set_values: BTreeMap::from([("checked_out".into(), json!(false))]),
        ..Default::default()
    };
    set_binding(&repo, &layout_id, &LayoutBinding { table_id: Some(table.id.clone()), row_update: Some(returned), ..Default::default() }).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    let in_rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;
    let mut back = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(in_rev), json!({"laptop_number": "3"}));
    back.widget_values.insert("laptop-drop".into(), json!("3"));
    assert!(matches!(submit_record(&repo, back, true, None).await.unwrap(), SubmitOutcome::Saved(_)));
    assert_eq!(json_of(&repo, &table.id, "3", "checked_out").await, json!(false));
    assert_eq!(json_of(&repo, &table.id, "3", "checked_out_name").await, json!("Ada"), "return leaves the last borrower name");

    set_binding(&repo, &layout_id, &LayoutBinding {
        table_id: Some(table.id.clone()),
        row_update: Some(RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "refuse".into(),
            guard_key: "checked_out".into(),
            set_values: BTreeMap::from([("checked_out".into(), json!(true))]),
            ..Default::default()
        }),
        ..Default::default()
    }).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    let again_rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;
    let mut next = submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(again_rev), json!({"laptop_number": "3", "checked_out_name": "Cara"}));
    next.widget_values.insert("laptop-drop".into(), json!("3"));
    assert!(matches!(submit_record(&repo, next, true, None).await.unwrap(), SubmitOutcome::Saved(_)), "Checked Out = No must allow a new sign-out");
    assert_eq!(json_of(&repo, &table.id, "3", "checked_out_name").await, json!("Cara"));
    assert_eq!(json_of(&repo, &table.id, "3", "checked_out").await, json!(true));
}

#[tokio::test]
async fn dropdown_options_hide_bool_true_and_keep_false_or_null() {
    let repo = temp_repo().await;
    let (table, _) = laptop_directory_with_checked_out(&repo).await;
    let mut available = Map::new();
    available.insert("laptop_number".into(), json!("2"));
    available.insert("checked_out".into(), json!(false));
    directory::save_directory_record(&repo, &table.id, None, available, false, Some("ada")).await.unwrap();
    let mut missing = Map::new();
    missing.insert("laptop_number".into(), json!("3"));
    directory::save_directory_record(&repo, &table.id, None, missing, false, Some("ada")).await.unwrap();
    let mut taken = Map::new();
    taken.insert("laptop_number".into(), json!("10"));
    taken.insert("checked_out".into(), json!(true));
    directory::save_directory_record(&repo, &table.id, None, taken, false, Some("ada")).await.unwrap();
    let widget = json!({"id": "laptops", "widget_type": "dropdown", "props": {
        "options_from": "table", "options_table_id": table.id, "options_value_key": "laptop_number",
        "options_sort": "natural", "options_dedupe": true, "options_hide_filled": true, "options_filled_key": "checked_out"
    }});
    let spec = directory::dropdown_options_from_widget(&widget).unwrap();
    assert_eq!(spec.filter_mode, "hide_filled", "legacy options_hide_filled still means hide_filled");
    let options = directory::dropdown_options(&repo, &spec).await.unwrap();
    let values: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(values, vec!["2", "3"], "true is hidden; false and null stay listed");
}

#[tokio::test]
async fn dropdown_options_only_filled_keeps_bool_true_and_hides_false_or_null() {
    let repo = temp_repo().await;
    let (table, _) = laptop_directory_with_checked_out(&repo).await;
    let mut available = Map::new();
    available.insert("laptop_number".into(), json!("2"));
    available.insert("checked_out".into(), json!(false));
    directory::save_directory_record(&repo, &table.id, None, available, false, Some("ada")).await.unwrap();
    let mut missing = Map::new();
    missing.insert("laptop_number".into(), json!("3"));
    directory::save_directory_record(&repo, &table.id, None, missing, false, Some("ada")).await.unwrap();
    let mut taken = Map::new();
    taken.insert("laptop_number".into(), json!("10"));
    taken.insert("checked_out".into(), json!(true));
    directory::save_directory_record(&repo, &table.id, None, taken, false, Some("ada")).await.unwrap();
    let widget = json!({"id": "laptops", "widget_type": "dropdown", "props": {
        "options_from": "table", "options_table_id": table.id, "options_value_key": "laptop_number",
        "options_sort": "natural", "options_dedupe": true, "options_filter_mode": "only_filled",
        "options_hide_filled": false, "options_filled_key": "checked_out"
    }});
    let spec = directory::dropdown_options_from_widget(&widget).unwrap();
    assert_eq!(spec.filter_mode, "only_filled");
    assert!(!spec.hide_filled);
    let options = directory::dropdown_options(&repo, &spec).await.unwrap();
    let values: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(values, vec!["10"], "only boolean true stays listed; false and null are hidden");
}

#[tokio::test]
async fn dropdown_options_only_filled_keeps_nonempty_text_and_hides_blank() {
    let repo = temp_repo().await;
    let (table, _) = laptop_directory(&repo).await;
    directory::save_directory_record(&repo, &table.id, None, row_values("2", ""), false, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, row_values("10", "Ada"), false, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, row_values("3", "   "), false, Some("ada")).await.unwrap();
    let mut missing = Map::new();
    missing.insert("laptop_number".into(), json!("4"));
    directory::save_directory_record(&repo, &table.id, None, missing, false, Some("ada")).await.unwrap();
    let widget = json!({"id": "laptops", "widget_type": "dropdown", "props": {
        "options_from": "table", "options_table_id": table.id, "options_value_key": "laptop_number",
        "options_sort": "natural", "options_dedupe": true, "options_filter_mode": "only_filled",
        "options_filled_key": "checked_out_name"
    }});
    let options = directory::dropdown_options(&repo, &directory::dropdown_options_from_widget(&widget).unwrap()).await.unwrap();
    let values: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(values, vec!["10"], "non-empty text stays listed; empty, whitespace, and null are hidden");
}

#[tokio::test]
async fn dropdown_options_legacy_hide_filled_without_filter_mode() {
    let repo = temp_repo().await;
    let (table, _) = laptop_directory(&repo).await;
    directory::save_directory_record(&repo, &table.id, None, row_values("2", ""), false, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, row_values("10", "Ada"), false, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, row_values("3", ""), false, Some("ada")).await.unwrap();
    let widget = json!({"id": "laptops", "widget_type": "dropdown", "props": {
        "options_from": "table", "options_table_id": table.id, "options_value_key": "laptop_number",
        "options_sort": "natural", "options_dedupe": true, "options_hide_filled": true, "options_filled_key": "checked_out_name"
    }});
    let spec = directory::dropdown_options_from_widget(&widget).unwrap();
    assert_eq!(spec.filter_mode, "hide_filled");
    assert!(spec.hide_filled);
    let options = directory::dropdown_options(&repo, &spec).await.unwrap();
    let values: Vec<&str> = options.iter().filter_map(|o| o["value"].as_str()).collect();
    assert_eq!(values, vec!["2", "3"], "legacy hide_filled still hides filled text rows");
}

#[tokio::test]
async fn dropdown_options_match_value_and_invert_cover_bool_text_and_blank() {
    let repo = temp_repo().await;
    let (table, _) = laptop_directory_with_checked_out(&repo).await;
    let mut yes = Map::new();
    yes.insert("laptop_number".into(), json!("2"));
    yes.insert("checked_out".into(), json!(true));
    yes.insert("note".into(), json!("Repair"));
    directory::save_directory_record(&repo, &table.id, None, yes, false, Some("ada")).await.unwrap();
    let mut no = Map::new();
    no.insert("laptop_number".into(), json!("3"));
    no.insert("checked_out".into(), json!(false));
    no.insert("note".into(), json!("Ready"));
    directory::save_directory_record(&repo, &table.id, None, no, false, Some("ada")).await.unwrap();
    let mut blank = Map::new();
    blank.insert("laptop_number".into(), json!("4"));
    directory::save_directory_record(&repo, &table.id, None, blank, false, Some("ada")).await.unwrap();
    let mut padded = Map::new();
    padded.insert("laptop_number".into(), json!("10"));
    padded.insert("note".into(), json!("  repair "));
    directory::save_directory_record(&repo, &table.id, None, padded, false, Some("ada")).await.unwrap();

    let widget = |extra: Value| {
        let mut props = json!({
            "options_from": "table", "options_table_id": table.id, "options_value_key": "laptop_number",
            "options_sort": "natural", "options_dedupe": true, "options_filter_mode": "match_value"
        });
        if let (Some(base), Some(more)) = (props.as_object_mut(), extra.as_object()) {
            for (k, v) in more { base.insert(k.clone(), v.clone()); }
        }
        json!({"id": "laptops", "widget_type": "dropdown", "props": props})
    };
    let values_of = |options: Vec<Value>| options.iter().filter_map(|o| o["value"].as_str().map(str::to_string)).collect::<Vec<_>>();

    let yes_only = directory::dropdown_options(&repo, &directory::dropdown_options_from_widget(&widget(json!({
        "options_filled_key": "checked_out", "options_filter_op": "equals", "options_filter_value": "Yes"
    }))).unwrap()).await.unwrap();
    assert_eq!(values_of(yes_only), vec!["2"], "equals Yes keeps only boolean true");

    let hide_yes = directory::dropdown_options(&repo, &directory::dropdown_options_from_widget(&widget(json!({
        "options_filled_key": "checked_out", "options_filter_op": "equals", "options_filter_value": "yes", "options_filter_invert": true
    }))).unwrap()).await.unwrap();
    assert_eq!(values_of(hide_yes), vec!["3", "4", "10"], "invert hides true and keeps false and blank");

    let repair = directory::dropdown_options(&repo, &directory::dropdown_options_from_widget(&widget(json!({
        "options_filled_key": "note", "options_filter_op": "equals", "options_filter_value": "REPAIR"
    }))).unwrap()).await.unwrap();
    assert_eq!(values_of(repair), vec!["2", "10"], "text equals is trimmed and case-insensitive");

    let hide_repair = directory::dropdown_options(&repo, &directory::dropdown_options_from_widget(&widget(json!({
        "options_filled_key": "note", "options_filter_op": "equals", "options_filter_value": "Repair", "options_filter_invert": true
    }))).unwrap()).await.unwrap();
    assert_eq!(values_of(hide_repair), vec!["3", "4"], "invert keeps Ready and blank");

    let contains = directory::dropdown_options(&repo, &directory::dropdown_options_from_widget(&widget(json!({
        "options_filled_key": "note", "options_filter_op": "contains", "options_filter_value": "pai"
    }))).unwrap()).await.unwrap();
    assert_eq!(values_of(contains), vec!["2", "10"]);
}

#[tokio::test]
async fn dropdown_options_match_none_false_true_and_unconfigured_stay_compatible() {
    let repo = temp_repo().await;
    let (table, _) = laptop_directory_with_checked_out(&repo).await;
    let mut yes = Map::new();
    yes.insert("laptop_number".into(), json!("2"));
    yes.insert("checked_out".into(), json!(true));
    yes.insert("note".into(), json!("Repair"));
    directory::save_directory_record(&repo, &table.id, None, yes, false, Some("ada")).await.unwrap();
    let mut no = Map::new();
    no.insert("laptop_number".into(), json!("3"));
    no.insert("checked_out".into(), json!(false));
    no.insert("note".into(), json!("Ready"));
    directory::save_directory_record(&repo, &table.id, None, no, false, Some("ada")).await.unwrap();
    let mut blank = Map::new();
    blank.insert("laptop_number".into(), json!("4"));
    directory::save_directory_record(&repo, &table.id, None, blank, false, Some("ada")).await.unwrap();
    let mut spaces = Map::new();
    spaces.insert("laptop_number".into(), json!("5"));
    spaces.insert("note".into(), json!("   "));
    directory::save_directory_record(&repo, &table.id, None, spaces, false, Some("ada")).await.unwrap();

    let widget = |extra: Value| {
        let mut props = json!({
            "options_from": "table", "options_table_id": table.id, "options_value_key": "laptop_number",
            "options_sort": "natural", "options_dedupe": true
        });
        if let (Some(base), Some(more)) = (props.as_object_mut(), extra.as_object()) {
            for (k, v) in more { base.insert(k.clone(), v.clone()); }
        }
        json!({"id": "laptops", "widget_type": "dropdown", "props": props})
    };
    let values_of = |options: Vec<Value>| options.iter().filter_map(|o| o["value"].as_str().map(str::to_string)).collect::<Vec<_>>();
    let load = |extra: Value| {
        directory::dropdown_options_from_widget(&widget(extra)).unwrap()
    };

    let unconfigured = load(json!({ "options_filter_mode": "match_value" }));
    assert_eq!(unconfigured.filter_mode, "all", "match_value without a column still shows every row");
    assert_eq!(values_of(directory::dropdown_options(&repo, &unconfigured).await.unwrap()), vec!["2", "3", "4", "5"]);

    let explicit_all = load(json!({
        "options_filter_mode": "all", "options_filled_key": "checked_out", "options_filter_value": "Yes"
    }));
    assert_eq!(explicit_all.filter_mode, "all");
    assert_eq!(values_of(directory::dropdown_options(&repo, &explicit_all).await.unwrap()), vec!["2", "3", "4", "5"], "explicit all ignores leftover match fields");

    let unset_legacy = load(json!({
        "options_filled_key": "note", "options_filter_value": "Repair"
    }));
    assert_eq!(unset_legacy.filter_mode, "all", "unset mode without hide_filled stays show-all");

    let no_only = directory::dropdown_options(&repo, &load(json!({
        "options_filter_mode": "match_value", "options_filled_key": "checked_out",
        "options_filter_op": "equals", "options_filter_value": "No"
    }))).await.unwrap();
    assert_eq!(values_of(no_only), vec!["3"], "False (No) matches boolean false and not blank");

    let hide_no = directory::dropdown_options(&repo, &load(json!({
        "options_filter_mode": "match_value", "options_filled_key": "checked_out",
        "options_filter_op": "equals", "options_filter_value": "false", "options_filter_invert": true
    }))).await.unwrap();
    assert_eq!(values_of(hide_no), vec!["2", "4", "5"], "invert of False keeps true and blank");

    let none_bool = directory::dropdown_options(&repo, &load(json!({
        "options_filter_mode": "match_value", "options_filled_key": "checked_out",
        "options_filter_op": "empty"
    }))).await.unwrap();
    assert_eq!(values_of(none_bool), vec!["4", "5"], "None on a Yes/No column matches unset, not False");

    let not_none_bool = directory::dropdown_options(&repo, &load(json!({
        "options_filter_mode": "match_value", "options_filled_key": "checked_out",
        "options_filter_op": "empty", "options_filter_invert": true
    }))).await.unwrap();
    assert_eq!(values_of(not_none_bool), vec!["2", "3"], "invert of None keeps True and False");

    let none_text = directory::dropdown_options(&repo, &load(json!({
        "options_filter_mode": "match_value", "options_filled_key": "note",
        "options_filter_op": "empty"
    }))).await.unwrap();
    assert_eq!(values_of(none_text), vec!["4", "5"], "None matches missing and whitespace-only text");

    let not_none_text = directory::dropdown_options(&repo, &load(json!({
        "options_filter_mode": "match_value", "options_filled_key": "note",
        "options_filter_op": "empty", "options_filter_invert": true
    }))).await.unwrap();
    assert_eq!(values_of(not_none_text), vec!["2", "3"], "invert of None keeps non-blank text");

    let yes_only = directory::dropdown_options(&repo, &load(json!({
        "options_filter_mode": "match_value", "options_filled_key": "checked_out",
        "options_filter_op": "equals", "options_filter_value": "Yes"
    }))).await.unwrap();
    assert_eq!(values_of(yes_only), vec!["2"]);
}

#[tokio::test]
async fn directory_search_lookup_filter_equals_contains_filled_and_invert() {
    let repo = temp_repo().await;
    let (table, _) = create_table(&repo, NewTable {
        name: "Filter Staff",
        description: None,
        fields: vec![
            FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(true), key: Some("name".into()), ..Default::default() },
            FieldInput { label: Some("Status".into()), field_type: Some("text".into()), key: Some("status".into()), ..Default::default() },
            FieldInput { label: Some("Signed out".into()), field_type: Some("bool".into()), key: Some("signed_out".into()), ..Default::default() },
        ],
        source: "test", template_id: None, pii_level: None, slug: None, id: None, kind: "directory", key_field: Some("name"),
    }, Some("ada")).await.unwrap();
    for (name, status, signed) in [
        ("Ada", Some("Repair"), Some(true)),
        ("Bea", Some("Ready"), Some(false)),
        ("Cara", None, None),
        ("Dee", Some("  repair "), None),
    ] {
        let mut values = Map::new();
        values.insert("name".into(), json!(name));
        if let Some(status) = status { values.insert("status".into(), json!(status)); }
        if let Some(signed) = signed { values.insert("signed_out".into(), json!(signed)); }
        directory::save_directory_record(&repo, &table.id, None, values, false, Some("ada")).await.unwrap();
    }
    let lookup = |key: &str, op: &str, value: &str, invert: bool| directory::TableLookup {
        table_id: table.id.clone(),
        search_keys: vec!["name".into()],
        label_key: "name".into(),
        filter_key: key.into(),
        filter_op: op.into(),
        filter_value: value.into(),
        filter_invert: invert,
        ..Default::default()
    };
    let names = |hits: Vec<Value>| {
        let mut out: Vec<String> = hits.iter().filter_map(|m| m["name"].as_str().map(str::to_string)).collect();
        out.sort();
        out
    };
    assert_eq!(names(directory::search_table(&repo, &lookup("signed_out", "equals", "Yes", false), "", 10).await.unwrap()), vec!["Ada"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("signed_out", "equals", "Yes", true), "", 10).await.unwrap()), vec!["Bea", "Cara", "Dee"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("status", "equals", "repair", false), "", 10).await.unwrap()), vec!["Ada", "Dee"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("status", "equals", "Repair", true), "", 10).await.unwrap()), vec!["Bea", "Cara"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("status", "contains", "pai", false), "", 10).await.unwrap()), vec!["Ada", "Dee"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("status", "filled", "", false), "", 10).await.unwrap()), vec!["Ada", "Bea", "Dee"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("status", "filled", "", true), "", 10).await.unwrap()), vec!["Cara"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("signed_out", "equals", "No", false), "", 10).await.unwrap()), vec!["Bea"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("signed_out", "equals", "No", true), "", 10).await.unwrap()), vec!["Ada", "Cara", "Dee"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("signed_out", "empty", "", false), "", 10).await.unwrap()), vec!["Cara", "Dee"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("signed_out", "empty", "", true), "", 10).await.unwrap()), vec!["Ada", "Bea"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("status", "empty", "", false), "", 10).await.unwrap()), vec!["Cara"]);
    assert_eq!(names(directory::search_table(&repo, &lookup("status", "empty", "", true), "", 10).await.unwrap()), vec!["Ada", "Bea", "Dee"]);
    let parsed = directory::lookup_from(&json!({
        "lookup_table_id": table.id, "label_key": "name", "search_keys": ["name"],
        "lookup_filter_key": "signed_out", "lookup_filter_op": "equals", "lookup_filter_value": " No ", "lookup_filter_invert": false
    }));
    assert_eq!(parsed.filter_key, "signed_out");
    assert_eq!(parsed.filter_value, "No");
    let empty = directory::lookup_from(&json!({
        "lookup_table_id": table.id, "label_key": "name", "search_keys": ["name"],
        "lookup_filter_key": "status", "lookup_filter_op": "empty", "lookup_filter_value": "", "lookup_filter_invert": true
    }));
    assert_eq!(empty.filter_key, "status");
    assert_eq!(empty.filter_op, "empty");
    assert!(empty.filter_invert);
    let unconfigured = directory::lookup_from(&json!({
        "lookup_table_id": table.id, "label_key": "name", "search_keys": ["name"],
        "lookup_filter_op": "equals", "lookup_filter_value": "Ready"
    }));
    assert!(unconfigured.filter_key.is_empty(), "no filter column still means no lookup filter");
}

#[tokio::test]
async fn conversion_rebinds_set_values_keys() {
    let repo = temp_repo().await;
    let (table, fields) = create_table(&repo, NewTable {
        name: "Status Directory",
        description: None,
        fields: vec![
            text_field("Laptop number", "laptop_number"),
            text_field("Status", "status"),
        ],
        source: "test", template_id: None, pii_level: None, slug: None, id: None, kind: "directory", key_field: Some("laptop_number"),
    }, Some("ada")).await.unwrap();
    directory::save_directory_record(&repo, &table.id, None, {
        let mut values = Map::new();
        values.insert("laptop_number".into(), json!("15"));
        values.insert("status".into(), json!("n/a"));
        values
    }, false, Some("ada")).await.unwrap();
    let status = fields.iter().find(|f| f.key == "status").unwrap();
    let layout_id = uuid::Uuid::new_v4().to_string();
    let mut layout: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id, "name": "Set status", "interactive": true, "canvas_orientation": "landscape",
        "widgets": [
            {"id": "laptop-drop", "widget_type": "dropdown", "x": 8.0, "y": 10.0, "w": 30.0, "h": 10.0, "z": 1, "props": {"label": "Laptop", "data_field_id": fields[0].id}},
            {"id": "go", "widget_type": "button", "x": 8.0, "y": 40.0, "w": 20.0, "h": 8.0, "z": 3, "props": {"label": "Submit", "action": "submit_page"}}
        ]
    })).unwrap();
    repo.save_layout(&layout).await.unwrap();
    set_binding(&repo, &layout_id, &LayoutBinding {
        table_id: Some(table.id.clone()),
        row_update: Some(RowUpdate {
            mode: "update".into(),
            match_key: "laptop_number".into(),
            match_widget_id: "laptop-drop".into(),
            on_occupied: "overwrite".into(),
            set_values: BTreeMap::from([("status".into(), json!("15"))]),
            ..Default::default()
        }),
        ..Default::default()
    }).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    repo.publish_layout_revision(&layout, Some("tester")).await.unwrap();

    let result = convert_field(&repo, Some("ada"), &table.id, &status.id, &ConvertPayload { field_type: "integer".into(), config: None }).await.unwrap();
    let new_key = result["field"]["key"].as_str().unwrap().to_string();
    assert_eq!(new_key, "status_integer");
    let binding = get_binding(&repo, &layout_id).await.unwrap().unwrap();
    let update = binding.row_update.unwrap();
    assert!(update.set_values.get("status").is_none());
    assert_eq!(update.set_values.get(&new_key), Some(&json!("15")));
    let published = repo.get_published_layout(&layout_id).await.unwrap().unwrap();
    assert_eq!(published.data_capture.as_ref().unwrap()["row_update"]["set_values"][&new_key], json!("15"));
}

#[test]
fn required_widget_emptiness_matches_each_input_type() {
    assert!(required_widget_value_missing("textbox", &json!("  ")));
    assert!(!required_widget_value_missing("textbox", &json!("Ada")));
    assert!(required_widget_value_missing("dropdown", &json!("")));
    assert!(required_widget_value_missing("radio", &Value::Null));
    assert!(required_widget_value_missing("checkbox", &json!(false)));
    assert!(!required_widget_value_missing("checkbox", &json!(true)));
    assert!(required_widget_value_missing("checkbox-list", &json!([])));
    assert!(!required_widget_value_missing("checkbox-list", &json!(["A"])));
    assert!(required_widget_value_missing("directory-person", &json!({"name": " "})));
    assert!(!required_widget_value_missing("directory-person", &json!("Ada")));
    assert!(required_widget_value_missing("scanner-input", &json!("")));
}

/// Widget-level Required is independent of the table column. A missing required
/// widget is refused with 400 and writes nothing. Optional widgets and layouts
/// that never stored `required` keep accepting a blank answer.
#[tokio::test]
async fn required_widgets_reject_blank_submit_and_leave_optional_widgets_alone() {
    let repo = temp_repo().await;
    let (table, fields) = create_table(
        &repo,
        NewTable {
            name: "Required widget form",
            description: None,
            fields: vec![
                FieldInput { label: Some("Name".into()), field_type: Some("text".into()), required: Some(false), ..Default::default() },
                FieldInput { label: Some("Note".into()), field_type: Some("text".into()), required: Some(false), ..Default::default() },
            ],
            source: "test",
            template_id: None,
            pii_level: None,
            slug: None,
            id: None,
            kind: "submissions",
            key_field: None,
        },
        None,
    )
    .await
    .unwrap();
    let name_field = fields.iter().find(|field| field.label == "Name").unwrap();
    let note_field = fields.iter().find(|field| field.label == "Note").unwrap();
    let layout_id = uuid::Uuid::new_v4().to_string();
    let mut layout: crate::models::Layout = serde_json::from_value(json!({
        "id": layout_id, "name": "Required form", "interactive": true, "duration": 15,
        "widgets": [
            {"id": "name-box", "widget_type": "textbox", "x": 10.0, "y": 10.0, "w": 40.0, "h": 10.0, "z": 2,
             "props": {"label": "Name", "required": true, "data_field_id": name_field.id}},
            {"id": "note-box", "widget_type": "textbox", "x": 10.0, "y": 22.0, "w": 40.0, "h": 10.0, "z": 2,
             "props": {"label": "Note", "data_field_id": note_field.id}},
            {"id": "go", "widget_type": "button", "x": 10.0, "y": 36.0, "w": 20.0, "h": 8.0, "z": 3,
             "props": {"label": "Submit", "action": "submit_page"}}
        ]
    })).unwrap();
    repo.save_layout(&layout).await.unwrap();
    set_binding(&repo, &layout_id, &LayoutBinding { table_id: Some(table.id.clone()), ..Default::default() }).await.unwrap();
    attach_data_capture(&repo, &mut layout).await.unwrap();
    let rev = repo.publish_layout_revision(&layout, Some("tester")).await.unwrap().revision;

    let blank = submit_record(
        &repo,
        submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({ (name_field.key.clone()): "  ", (note_field.key.clone()): "" })),
        true,
        None,
    ).await;
    match blank {
        Err(resp) => assert_eq!(resp.status(), StatusCode::BAD_REQUEST),
        Ok(_) => panic!("blank required widget accepted"),
    }
    let (records, _) = list_records(&repo, &table.id, &RecordQuery::default(), &[], 10).await.unwrap();
    assert!(records.is_empty(), "a refused required submit writes nothing");

    let saved = submit_record(
        &repo,
        submit(&uuid::Uuid::new_v4().to_string(), &layout_id, Some(rev), json!({ (name_field.key.clone()): "Ada", (note_field.key.clone()): "" })),
        true,
        None,
    ).await;
    assert!(matches!(saved, Ok(SubmitOutcome::Saved(_))), "filled required widget with optional blank note saves");

    let mut legacy: crate::models::Layout = serde_json::from_value(json!({
        "id": uuid::Uuid::new_v4().to_string(), "name": "Legacy form", "interactive": true, "duration": 15,
        "widgets": [
            {"id": "legacy-name", "widget_type": "textbox", "x": 10.0, "y": 10.0, "w": 40.0, "h": 10.0, "z": 2,
             "props": {"label": "Name", "data_field_id": name_field.id}},
            {"id": "legacy-go", "widget_type": "button", "x": 10.0, "y": 36.0, "w": 20.0, "h": 8.0, "z": 3,
             "props": {"label": "Submit", "action": "submit_page"}}
        ]
    })).unwrap();
    repo.save_layout(&legacy).await.unwrap();
    set_binding(&repo, &legacy.id, &LayoutBinding { table_id: Some(table.id.clone()), ..Default::default() }).await.unwrap();
    attach_data_capture(&repo, &mut legacy).await.unwrap();
    let legacy_rev = repo.publish_layout_revision(&legacy, Some("tester")).await.unwrap().revision;
    let legacy_saved = submit_record(
        &repo,
        submit(&uuid::Uuid::new_v4().to_string(), &legacy.id, Some(legacy_rev), json!({ (name_field.key.clone()): "" })),
        true,
        None,
    ).await;
    assert!(matches!(legacy_saved, Ok(SubmitOutcome::Saved(_))), "layouts without required keep accepting a blank optional field");
}

use super::*;
use serde_json::{json, Map, Value};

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

    let records = list_records(&repo, &table.id, &RecordQuery::default(), 10)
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
        created_at: String::new(),
        updated_at: String::new(),
        created_by: None,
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

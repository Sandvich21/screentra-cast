//! Repository tests for [`PostgresStore`], ported from the removed SQLite `Database` tests.
//! Each test gets its own empty database from [`crate::test_db`].

use super::*;
use crate::models::*;
use crate::schedule::ScheduleEntry;

/// Run literal SQL on the store's own connection.
async fn sql(db: &PostgresStore, statements: &str) {
    db.db().await.expect("test connection").batch_execute(statements).await.expect("test SQL");
}

async fn count(db: &PostgresStore, query: &str) -> i64 {
    db.db().await.expect("test connection").query_one(query, &[]).await.expect("test count").get(0)
}

    #[tokio::test]
    async fn schedule_display_settings_round_trip_persists_brightness_and_contrast() {
        let db = crate::test_db::store().await;
        let entry = ScheduleEntry {
            id: "settings-1".into(),
            display: "client-a:DP-1".into(),
            layout_id: String::new(),
            layout_set_id: None,
            day_of_week: crate::schedule::DAY_EVERY,
            day_windows: Vec::new(),
            start_time: "08:00".into(),
            end_time: "17:00".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            action: "display_settings".into(),
            target_client: Some("client-a".into()),
            power_state: None,
            display_name: Some("Display 1".into()),
            control_method: Some("ddc".into()),
            display_index: Some(1),
            brightness: Some(35),
            contrast: Some(80),
            end_action: "none".into(),
        };
        db.create_schedule(&entry).await.expect("create");
        let loaded = db.get_schedule("settings-1").await.expect("get").expect("row");
        assert_eq!(loaded.brightness, Some(35));
        assert_eq!(loaded.contrast, Some(80));
        assert_eq!(loaded.display_index, Some(1));
    }

    #[tokio::test]
    async fn schedule_day_windows_round_trip_and_active_lookup_uses_day_specific_times() {
        let db = crate::test_db::store().await;
        let windows: Vec<crate::schedule::ScheduleDayWindow> = (0..7)
            .map(|day| crate::schedule::ScheduleDayWindow {
                day,
                enabled: day == 1 || day == 2,
                intervals: (day == 1).then(|| vec![
                    crate::schedule::ScheduleTimeWindow { start_time: "08:30".into(), end_time: "10:00".into() },
                    crate::schedule::ScheduleTimeWindow { start_time: "12:00".into(), end_time: "16:00".into() },
                ]),
                start_time: if day == 1 { "08:30" } else if day == 2 { "10:00" } else { "09:00" }.into(),
                end_time: if day == 1 { "10:00" } else if day == 2 { "18:30" } else { "17:00" }.into(),
            })
            .collect();
        let entry = ScheduleEntry {
            id: "daily-window-1".into(),
            display: "client-a:HDMI-A-1".into(),
            layout_id: String::new(),
            layout_set_id: None,
            day_of_week: (1 << 1) | (1 << 2),
            day_windows: windows.clone(),
            start_time: "08:30".into(),
            end_time: "10:00".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            action: "power_on".into(),
            target_client: Some("client-a".into()),
            power_state: Some("on".into()),
            display_name: None,
            control_method: Some("auto".into()),
            display_index: Some(0),
            brightness: None,
            contrast: None,
            end_action: "none".into(),
        };
        db.create_schedule(&entry).await.expect("create day-specific schedule");
        let stored = db.get_schedule(&entry.id).await.expect("read schedule").expect("schedule row");
        assert_eq!(stored.day_windows, windows);
        assert!(db.get_active_schedules_full("09:00", 1).await.expect("Monday first interval").iter().any(|schedule| schedule.id == entry.id));
        assert!(!db.get_active_schedules_full("11:00", 1).await.expect("Monday interval gap").iter().any(|schedule| schedule.id == entry.id));
        assert!(db.get_active_schedules_full("13:00", 1).await.expect("Monday second interval").iter().any(|schedule| schedule.id == entry.id));
        assert!(!db.get_active_schedules_full("09:00", 2).await.expect("Tuesday inactive schedules").iter().any(|schedule| schedule.id == entry.id));
        assert!(db.get_active_schedules_full("10:00", 2).await.expect("Tuesday active schedules").iter().any(|schedule| schedule.id == entry.id));
        assert!(!db.get_active_schedules_full("12:00", 3).await.expect("Wednesday schedules").iter().any(|schedule| schedule.id == entry.id));
    }

    #[tokio::test]
    async fn active_schedule_lookup_filters_before_the_limit() {
        let db = crate::test_db::store().await;
        sql(
            &db,
            "INSERT INTO schedules(id,display,layout_id,day_of_week,start_time,end_time,created_at) SELECT 'inactive-' || lpad(i::text,5,'0'),'DP-1',NULL,1,'07:00','08:00','2026-01-01T00:00:00Z' FROM generate_series(1,10000) AS i",
        )
        .await;
        let active = ScheduleEntry {
            id: "active-after-prefix".into(),
            display: "DP-1".into(),
            layout_id: String::new(),
            layout_set_id: None,
            day_of_week: 1 << 1,
            day_windows: Vec::new(),
            start_time: "08:00".into(),
            end_time: "10:00".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            action: "switch_layout".into(),
            target_client: None,
            power_state: None,
            display_name: None,
            control_method: None,
            display_index: None,
            brightness: None,
            contrast: None,
            end_action: "none".into(),
        };
        db.create_schedule(&active).await.expect("create active schedule after the prefix");

        let active_schedules = db
            .get_active_schedules_full("09:00", 1)
            .await
            .expect("get active schedules");
        assert!(active_schedules.iter().any(|schedule| schedule.id == active.id));
    }

    #[tokio::test]
    async fn addon_storage_round_trip_is_namespaced_and_upserted() {
        let db = crate::test_db::store().await;
        db.set_addon_storage("example.one", "settings", "{\"enabled\":true}", "2026-10-15T00:00:00Z").await
            .expect("insert addon storage");
        assert_eq!(
            db.get_addon_storage("example.one", "settings").await
                .expect("read addon storage"),
            Some("{\"enabled\":true}".to_string())
        );
        assert_eq!(
            db.get_addon_storage("example.two", "settings").await
                .expect("read other addon storage"),
            None
        );
        db.set_addon_storage("example.one", "settings", "{\"enabled\":false}", "2026-10-15T00:01:00Z").await
            .expect("upsert addon storage");
        assert_eq!(
            db.get_addon_storage("example.one", "settings").await
                .expect("read updated addon storage"),
            Some("{\"enabled\":false}".to_string())
        );
        assert!(db.delete_addon_storage("example.one", "settings").await.expect("delete addon storage"));
        assert!(!db.delete_addon_storage("example.one", "settings").await.expect("delete missing addon storage"));
    }

    #[tokio::test]
    async fn addon_storage_namespace_cleanup_removes_only_target_addon() {
        let db = crate::test_db::store().await;
        db.set_addon_storage("example.one", "settings", "{\"enabled\":true}", "2026-10-15T00:00:00Z").await
            .expect("insert first addon storage");
        db.set_addon_storage("example.one", "cache", "{\"count\":1}", "2026-10-15T00:00:00Z").await
            .expect("insert second addon storage");
        db.set_addon_storage("example.two", "settings", "{\"enabled\":false}", "2026-10-15T00:00:00Z").await
            .expect("insert other addon storage");

        assert_eq!(
            db.delete_addon_storage_namespace("example.one").await
                .expect("delete addon namespace"),
            2
        );
        assert_eq!(
            db.get_addon_storage("example.one", "settings").await
                .expect("read deleted addon storage"),
            None
        );
        assert_eq!(
            db.get_addon_storage("example.two", "settings").await
                .expect("read retained addon storage"),
            Some("{\"enabled\":false}".to_string())
        );
        assert_eq!(
            db.delete_addon_storage_namespace("example.one").await
                .expect("delete missing addon namespace"),
            0
        );
    }

    #[tokio::test]
    async fn client_addon_status_round_trip_and_client_delete_cleanup() {
        let db = crate::test_db::store().await;
        let payload = "{\"client_id\":\"status-client\",\"received_at\":\"2026-12-26T12:00:00Z\",\"report\":{\"at\":\"2026-12-26T12:00:00Z\",\"addons\":[],\"capabilities\":[],\"services\":[]}}";
        db.put_client_addon_status("status-client", payload, "2026-12-26T12:00:00Z")
            .await
            .expect("insert client addon status");
        assert_eq!(
            db.get_client_addon_status("status-client").await.expect("read status"),
            Some((payload.to_string(), "2026-12-26T12:00:00Z".to_string()))
        );
        assert!(!db
            .insert_client_addon_status_if_absent(
                "status-client",
                "{\"client_id\":\"status-client\",\"received_at\":\"2026-12-26T13:00:00Z\",\"report\":{\"at\":\"2026-12-26T13:00:00Z\",\"addons\":[],\"capabilities\":[],\"services\":[]}}",
                "2026-12-26T13:00:00Z",
            )
            .await
            .expect("keep existing status"));
        assert_eq!(
            db.get_client_addon_status("status-client")
                .await
                .expect("read kept status")
                .unwrap()
                .1,
            "2026-12-26T12:00:00Z"
        );
        let listed = db.list_client_addon_status().await.expect("list status");
        assert_eq!(listed.len(), 1);
        sql(&db, "INSERT INTO clients (id, name, address, last_seen) VALUES ('status-client', 'Status client', '127.0.0.1', '2026-12-26T12:00:00Z')").await;
        assert!(db.delete_client("status-client").await.expect("delete client"));
        assert!(db
            .get_client_addon_status("status-client")
            .await
            .expect("status removed with client")
            .is_none());
    }

    #[tokio::test]
    async fn delete_display_assignment_removes_targeted_row() {
        let db = crate::test_db::store().await;
        db.set_display_assignment("DP-1", Some("layout-A")).await
            .expect("set");
        db.set_display_assignment("DP-2", Some("layout-B")).await
            .expect("set");
        let deleted = db.delete_display_assignment("DP-1").await.expect("delete");
        assert_eq!(deleted, 1, "exactly one row should be deleted");
        let state = db.get_display_state().await.expect("get state");
        let displays: Vec<&str> = state
            .assignments
            .iter()
            .map(|a| a.display.as_str())
            .collect();
        assert!(
            displays.contains(&"DP-2"),
            "DP-2 must survive a targeted delete; got {:?}",
            displays
        );
        assert!(
            !displays.contains(&"DP-1"),
            "DP-1 must be gone; got {:?}",
            displays
        );
        let deleted_again = db.delete_display_assignment("DP-1").await.expect("delete");
        assert_eq!(deleted_again, 0);
    }

    #[tokio::test]
    async fn purge_expired_sessions_removes_only_expired() {
        let db = crate::test_db::store().await;
        let now = chrono::Utc::now().timestamp();
        db.create_session("expired-token", "user1", now - 3600).await
            .expect("create expired");
        db.create_session("valid-token", "user2", now + 3600).await
            .expect("create valid");
        let purged = db.purge_expired_sessions().await.expect("purge");
        assert_eq!(purged, 1, "exactly one row should be purged");
        assert_eq!(
            db.session_state("valid-token").await.expect("session state"),
            Some(false),
            "valid session must survive"
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM sessions").await, 1);
    }

    #[tokio::test]
    async fn log_schedule_run_roundtrips_via_list() {
        let db = crate::test_db::store().await;
        let now = "2026-09-12T22:00:00Z";
        let id1 = db
            .log_schedule_run("sched-1", "switch_layout", "DP-1", true, None, now).await
            .expect("log 1");
        let id2 = db
            .log_schedule_run("sched-1", "power_on", "client-42", true, Some("queued"), now).await
            .expect("log 2");
        let id3 = db
            .log_schedule_run("sched-2", "power_off", "", false, Some("no target"), now).await
            .expect("log 3");
        assert!(id2 > id1, "ids should be monotonic");
        assert!(id3 > id2);
        let rows = db.list_schedule_runs(10).await.expect("list");
        // Newest first
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].schedule_id, "sched-2");
        assert!(!rows[0].success);
        assert_eq!(rows[0].message.as_deref(), Some("no target"));
        assert_eq!(rows[1].action, "power_on");
        assert_eq!(rows[1].target, "client-42");
        assert_eq!(rows[2].action, "switch_layout");
        assert_eq!(rows[2].target, "DP-1");
    }

    #[tokio::test]
    async fn list_schedule_runs_clamps_limit() {
        let db = crate::test_db::store().await;
        for i in 0..5 {
            let _ = db
                .log_schedule_run(
                    "sched",
                    "switch_layout",
                    &format!("DP-{i}"),
                    true,
                    None,
                    "2026-09-12T22:00:00Z",
                ).await
                .expect("log");
        }
        // 0 should be clamped up to 1, huge value should be capped to 500
        let one = db.list_schedule_runs(0).await.expect("list 0");
        assert_eq!(one.len(), 1);
        let big = db.list_schedule_runs(10_000).await.expect("list big");
        assert_eq!(big.len(), 5, "only 5 rows exist; limit cap should not fabricate");
    }

    #[tokio::test]
    async fn count_stale_clients_uses_last_seen_recency() {
        let db = crate::test_db::store().await;
        // Two stale rows (old last_seen): one real, one virtual.
        // One fresh row (just now): real, should not be counted.
        let old = "2020-01-01T00:00:00Z";
        let fresh = chrono::Utc::now().to_rfc3339();
        sql(&db, &format!(
            "INSERT INTO clients (id, name, address, role, version, last_seen, enrolled, is_virtual) VALUES
                ('stale-1', 'stale', 'x', 'player', 'v1', '{old}', true, false),
                ('virtual-1', 'vclient', 'x', 'player', 'v1', '{old}', true, true),
                ('fresh-1', 'fresh', 'x', 'player', 'v1', '{fresh}', true, false)"
        )).await;
        // Threshold = 60s. Only the "stale-1" row should be counted:
        // virtual-1 is filtered by is_virtual=0, fresh-1 is filtered
        // by the recency threshold.
        let n = db.count_stale_clients(60).await.expect("count");
        assert_eq!(n, 1, "only stale-1 should be counted as stale");
        // A much wider threshold (years) catches only the old rows
        // and still excludes the fresh one.
        let n2 = db.count_stale_clients(60 * 60 * 24 * 365).await.expect("count wide");
        assert_eq!(n2, 1, "wide threshold still excludes virtual and fresh");
    }

    /// News ticker: round-trip the string "news" through the DB layer's
    /// widget_type deserializer. Before the News variant was added, the
    /// match arm fell through to _ => Text, so a News widget saved to a
    /// News feed cache: register a feed URL, upsert headlines, query,
    /// then check the "needing refresh" filter. Pins the schema and
    /// the time-window logic.
    #[tokio::test]
    async fn news_feed_round_trip_and_staleness() {
        use crate::models::NewsHeadline;
        let db = crate::test_db::store().await;

        // 1) Register a brand new URL. No cached headlines yet, last_fetched_at = "".
        let before = db.get_news_feed("https://example.com/feed.rss").await.expect("get");
        assert!(before.is_none(), "should be absent before registration");
        let after_reg = db
            .ensure_news_feed_registered("https://example.com/feed.rss").await
            .expect("register");
        assert!(after_reg.is_some(), "register should create the row");
        let empty = after_reg.unwrap();
        assert_eq!(empty.url, "https://example.com/feed.rss");
        assert_eq!(empty.headlines_json, "[]");
        assert_eq!(empty.last_fetched_at, "");

        // 2) A feed with last_fetched_at = "" is always stale.
        let stale = db.get_news_feeds_needing_refresh(3600).await.expect("stale");
        assert_eq!(stale.len(), 1, "empty feed should be stale");
        assert_eq!(stale[0].url, "https://example.com/feed.rss");

        // 3) Upsert some headlines. last_fetched_at is now set.
        let headlines = vec![
            NewsHeadline { title: "H1".into(), link: "https://x/1".into(), pub_date: "".into(), source: "S".into() },
            NewsHeadline { title: "H2".into(), link: "https://x/2".into(), pub_date: "".into(), source: "S".into() },
        ];
        let json = serde_json::to_string(&headlines).expect("ser");
        db.upsert_news_feed("https://example.com/feed.rss", "Example", &json, Some("etag-1"), Some("Mon, 01 Jan 2024 00:00:00 GMT")).await
            .expect("upsert");
        let got = db.get_news_feed("https://example.com/feed.rss").await.expect("get2").unwrap();
        assert_eq!(got.title, "Example");
        assert_eq!(got.headlines_json, json);
        assert_eq!(got.etag.as_deref(), Some("etag-1"));
        assert!(!got.last_fetched_at.is_empty());

        // 4) Right after upsert, with max_age = 1 hour, the feed is NOT stale.
        let stale_after = db.get_news_feeds_needing_refresh(3600).await.expect("stale2");
        assert_eq!(stale_after.len(), 0, "freshly fetched feed should not be stale");

        // 5) A just-upserted row is FRESH. With max_age=1s (which means
        //    "older than 1 second"), a 0-second-old row is NOT stale.
        //    This is the correct behavior: maintenance loop wants to
        //    refresh feeds that are older than the threshold, not
        //    feeds that were just fetched.
        let not_stale = db.get_news_feeds_needing_refresh(1).await.expect("stale3");
        assert_eq!(not_stale.len(), 0, "1-second-old threshold should NOT mark a just-upserted row as stale");
        // Sanity: a very lax threshold still should not mark it stale.
        let not_stale_lax = db.get_news_feeds_needing_refresh(86400).await.expect("stale4");
        assert_eq!(not_stale_lax.len(), 0, "lax threshold should not mark the fresh row as stale");

        // 5b) Backdate the row so it's older than the threshold, then
        //     verify the staleness filter catches it. This proves the
        //     < comparison works in the real direction (vs. the
        //     right-after-upsert case above which exercises the "not
        //     stale" branch).
        sql(&db, "UPDATE news_feeds SET last_fetched_at = '2020-01-01T00:00:00+00:00' WHERE url = 'https://example.com/feed.rss'").await;
        let stale_now = db.get_news_feeds_needing_refresh(60).await.expect("stale5");
        assert_eq!(stale_now.len(), 1, "backdated row should be stale with any sensible threshold");
        assert_eq!(stale_now[0].url, "https://example.com/feed.rss");

        // 6) record_news_feed_error should keep the old headlines but
        //    update last_fetched_at and set last_error.
        db.record_news_feed_error("https://example.com/feed.rss", "503 service unavailable").await
            .expect("record error");
        let with_err = db.get_news_feed("https://example.com/feed.rss").await.expect("get3").unwrap();
        assert_eq!(with_err.headlines_json, json, "old headlines should survive an error");
        assert_eq!(with_err.last_error.as_deref(), Some("503 service unavailable"));

        // 7) list_news_feeds should include ours.
        let all = db.list_news_feeds().await.expect("list");
        assert_eq!(all.len(), 1);
    }

    /// News ticker: round-trip the string "news" through the DB layer's
    /// widget_type deserializer. Before the News variant was added, the
    /// match arm fell through to _ => Text, so a News widget saved to a
    /// layout would come back as Text. This test pins the new behavior.
    #[tokio::test]
    async fn news_widget_type_round_trip() {
        use crate::models::WidgetType;
        // Forward direction: DB string -> enum variant.
        let parsed = crate::widget_registry::widget_type_from_wire("news");
        assert!(
            matches!(parsed, WidgetType::News),
            "expected WidgetType::News, got {:?}",
            parsed
        );
        // Reverse direction: enum variant -> JSON string. The enum has
        // `rename_all = "lowercase"` so the JSON form is "news".
        let s = serde_json::to_string(&WidgetType::News).expect("serialize");
        assert_eq!(s, "\"news\"");
    }

    #[tokio::test]
    async fn camera_widget_type_round_trip() {
        use crate::models::WidgetType;

        assert!(matches!(
            crate::widget_registry::widget_type_from_wire("camera"),
            WidgetType::Camera
        ));
        assert_eq!(
            serde_json::to_string(&WidgetType::Camera).expect("serialize camera"),
            "\"camera\""
        );
    }

    #[tokio::test]
    async fn user_repository_credentials_and_login_round_trip() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) VALUES ('user-1', 'Admin.User', 'Admin User', 'admin', 'hash-value', true, '2026-09-24T00:00:00Z', '2026-09-24T00:00:00Z')").await;
        let user = db
            .find_active_user_credentials("admin.user").await
            .expect("find credentials")
            .expect("active user");
        assert_eq!(user.0, "Admin.User");
        assert_eq!(user.1, "admin");
        assert_eq!(user.2, "hash-value");

        db.record_user_login("Admin.User", "2026-09-24T01:02:03Z").await
            .expect("record login");
        let row = db
            .db().await.expect("test connection")
            .query_one("SELECT last_login_at, updated_at FROM users WHERE id=$1", &[&"user-1"])
            .await
            .expect("read login timestamps");
        let updated: (String, String) = (row.get(0), row.get(1));
        assert_eq!(updated.0, "2026-09-24T01:02:03Z");
        assert_eq!(updated.1, "2026-09-24T01:02:03Z");
    }

    #[tokio::test]
    async fn initial_admin_creation_is_atomic_and_one_time() {
        let db = crate::test_db::store().await;
        assert_eq!(
            db.create_initial_admin(
                "admin-1",
                "owner",
                "Owner",
                "hash-1",
                "2026-09-24T00:00:00Z",
            ).await
            .expect("create initial admin"),
            true
        );
        assert_eq!(db.count_active_admins().await.expect("count admins"), 1);
        assert_eq!(
            db.create_initial_admin(
                "admin-2",
                "second-owner",
                "Second Owner",
                "hash-2",
                "2026-09-24T00:00:01Z",
            ).await
            .expect("repeat initial admin"),
            false
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM users").await, 1);
    }

    #[tokio::test]
    async fn bulk_client_assignment_rejects_oversized_id_lists() {
        let db = crate::test_db::store().await;
        let ids = vec!["client".to_string(); 10_001];
        let error = db
            .bulk_set_client_assignment(&ids, None).await
            .expect_err("oversized bulk assignment should fail");
        assert!(error.contains("too many client ids"));
    }

    #[tokio::test]
    async fn delete_client_cleans_heartbeat_history() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO clients (id, name, address, last_seen) VALUES ('heartbeat-client', 'Heartbeat client', '127.0.0.1', '2026-10-24T00:00:00Z');
            INSERT INTO client_heartbeats (client_id, recorded_at) VALUES ('heartbeat-client', '2026-10-24T00:00:00Z'), ('heartbeat-client', '2026-10-24T00:01:00Z')").await;

        assert!(db.delete_client("heartbeat-client").await.expect("delete client"));
        let remaining = count(&db, "SELECT COUNT(*) FROM client_heartbeats WHERE client_id = 'heartbeat-client'").await;
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn layout_set_lookup_rejects_oversized_layout_id_lists() {
        let db = crate::test_db::store().await;
        let ids = vec!["layout".to_string(); 10_001];
        let error = db
            .get_layout_sets_for_layouts(&ids).await
            .expect_err("oversized layout lookup should fail");
        assert!(error.contains("too many layout ids"));
    }

    #[tokio::test]
    async fn layout_set_entry_replacement_rejects_oversized_entry_lists() {
        let db = crate::test_db::store().await;
        let entries = (0..10_001)
            .map(|position| LayoutSetEntry {
                id: format!("entry-{position}"),
                layout_set_id: "set".to_string(),
                layout_id: format!("layout-{position}"),
                position,
                interval_secs: Some(30),
                transition: None,
                    publish_at: None,
                    expires_at: None,
            })
            .collect();
        let error = db
            .replace_layout_set_entries("set", entries).await
            .expect_err("oversized layout set replacement should fail");
        assert!(error.contains("too many layout set entries"));
    }

    #[tokio::test]
    async fn backup_repository_round_trip() {
        let db = crate::test_db::store().await;
        let backup = Backup {
            id: "backup-1".into(),
            name: "Backup 1".into(),
            created_at: "2026-09-24T00:00:00Z".into(),
            file_path: "/tmp/backup-1.tar.gz".into(),
            size_bytes: 42,
            consistency_mode: None,
            consistent_read_only: None,
        };
        db.insert_backup(&backup).await.expect("insert backup");
        assert_eq!(
            db.get_backup_file_path("backup-1").await.expect("get path"),
            backup.file_path
        );
        let listed = db.list_backups().await.expect("list backups");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, backup.id);
        assert_eq!(db.delete_backup("backup-1").await.expect("delete backup"), 1);
        assert_eq!(db.delete_backup("backup-1").await.expect("delete missing backup"), 0);
        assert!(db.get_backup_file_path("backup-1").await.is_err());
    }

    #[tokio::test]
    async fn audit_events_store_actor_and_bounded_detail() {
        let db = crate::test_db::store().await;
        let id = db
            .record_audit_event(
                Some("operator@example.invalid"),
                Some("operator"),
                "client_command",
                Some("client-1"),
                "success",
                Some(&"x".repeat(2000)),
                "2026-10-01T18:00:00Z",
            ).await
            .expect("record audit event");
        assert!(id > 0);
        let rows = db.list_audit_events(10).await.expect("list audit events");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].actor.as_deref(), Some("operator@example.invalid"));
        assert_eq!(rows[0].event_type, "client_command");
        assert_eq!(rows[0].target.as_deref(), Some("client-1"));
        assert!(rows[0].detail.as_deref().unwrap_or_default().len() <= 512);
    }

    #[tokio::test]
    async fn client_command_burst_allows_ten_then_cools_down_per_client_and_action() {
        let db = crate::test_db::store().await;
        // client_commands references clients(id).
        sql(&db, "INSERT INTO clients (id, name, address, last_seen) VALUES ('client-1', 'one', '127.0.0.1', '2026-10-01T00:00:00Z'), ('client-2', 'two', '127.0.0.1', '2026-10-01T00:00:00Z')").await;
        let now = chrono::Utc::now().to_rfc3339();
        for index in 1..=10 {
            db.queue_client_command(
                "client-1",
                "restart_client",
                Some(&index.to_string()),
                &now,
                Some("test"),
            ).await
            .unwrap_or_else(|error| panic!("command {index} should queue: {error}"));
            // Commands now queue in history; the burst counter is independent of
            // how many unfinished commands a client already holds.
        }
        let blocked = db.queue_client_command("client-1", "restart_client", None, &now, Some("test")).await;
        assert!(blocked.is_err());
        assert!(blocked.unwrap_err().starts_with("cooldown:"));
        db.queue_client_command("client-1", "refresh_cache", None, &now, Some("test")).await
            .expect("different action should have an independent burst");
        db.queue_client_command("client-2", "restart_client", None, &now, Some("test")).await
            .expect("different client should have an independent burst");
    }

    #[tokio::test]
    async fn list_client_heartbeats_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO clients (id, name, address, last_seen) VALUES ('heartbeat-client', 'Heartbeat Client', '127.0.0.1', '2026-10-01T00:00:00Z');
            INSERT INTO client_heartbeats (client_id, recorded_at) SELECT 'heartbeat-client', format('2026-10-01T00:%s:00Z', lpad((i % 60)::text, 2, '0')) FROM generate_series(0, 1000) AS g(i)").await;
        let heartbeats = db.list_client_heartbeats("heartbeat-client", 5_000).await.expect("list heartbeats");
        assert_eq!(heartbeats.len(), 1_000);
    }

    #[tokio::test]
    async fn interactive_theme_round_trips_and_classic_rows_omit_it() {
        let db = crate::test_db::store().await;
        let classic = Layout {
            id: "classic-theme".into(),
            name: "Classic".into(),
            widgets: vec![],
            interactive: true,
            canvas_orientation: "landscape".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: "2026-10-01T00:00:00Z".into(),
            updated_at: "2026-10-01T00:00:00Z".into(),
            data_capture: None,
            interactive_theme: None,
            kind: "interactive".into(), publish_at: None, expires_at: None,
        };
        db.save_layout(&classic).await.expect("save classic");
        let stored = db.get_layout(&classic.id).await.expect("get classic").expect("classic row");
        assert!(stored.interactive_theme.is_none());
        let modern = Layout {
            id: "modern-theme".into(),
            name: "Modern".into(),
            interactive_theme: Some(serde_json::json!({"version": 1, "preset": "light", "accent": "#1d4ed8"})),
            ..classic
        };
        db.save_layout(&modern).await.expect("save modern");
        let again = db.get_layout(&modern.id).await.expect("get modern").expect("modern row");
        assert_eq!(again.interactive_theme.as_ref().unwrap()["version"], 1);
        assert_eq!(again.interactive_theme.as_ref().unwrap()["preset"], "light");
        assert_eq!(again.interactive_theme.as_ref().unwrap()["accent"], "#1d4ed8");
    }

    #[tokio::test]
    async fn list_layouts_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO layouts (id, name, created_at, updated_at) SELECT format('layout-%s', lpad(i::text, 5, '0')), 'bounded layout', '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z' FROM generate_series(0, 10000) AS g(i)").await;

        let layouts = db.list_layouts().await.expect("list layouts");
        assert_eq!(layouts.len(), 10_000);
    }

    #[tokio::test]
    async fn list_layout_revisions_is_bounded() {
        let db = crate::test_db::store().await;
        let layout = Layout {
            id: "revision-layout".into(),
            name: "Revision layout".into(),
            widgets: vec![],
            interactive: false,
            canvas_orientation: "landscape".into(),
            folder_id: None,
            page_type: "single".into(),
            timing_mode: "global".into(),
            duration: 15,
            shuffle: false,
            items: vec![],
            created_at: "2026-10-01T00:00:00Z".into(),
            updated_at: "2026-10-01T00:00:00Z".into(),
            data_capture: None, interactive_theme: None, kind: "signage".into(), publish_at: None, expires_at: None,
        };
        let snapshot = serde_json::to_string(&layout).expect("encode snapshot");
        db.db().await.expect("test connection")
            .execute("INSERT INTO layouts (id, name, created_at, updated_at) VALUES ($1, $2, $3, $3)", &[&layout.id, &layout.name, &layout.created_at])
            .await
            .expect("insert layout");
        db.db().await.expect("test connection")
            .execute("INSERT INTO layout_revisions (layout_id, revision, snapshot, created_at) SELECT $1, i, $2, '2026-10-01T00:00:00Z' FROM generate_series(1, 1001) AS g(i)", &[&layout.id, &snapshot])
            .await
            .expect("insert revisions");

        let revisions = db
            .list_layout_revisions(&layout.id).await
            .expect("list revisions");
        assert_eq!(revisions.len(), 1_000);
        assert_eq!(revisions[0].revision, 1_001);
    }

    #[tokio::test]
    async fn list_layout_folders_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO layout_folders (id, name, created_at, updated_at) SELECT format('folder-%s', lpad(i::text, 5, '0')), 'bounded folder', '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z' FROM generate_series(0, 10000) AS g(i)").await;

        let folders = db.list_layout_folders().await.expect("list folders");
        assert_eq!(folders.len(), 10_000);
    }

    #[tokio::test]
    async fn list_users_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO users (id, username, display_name, password_hash, created_at, updated_at) SELECT format('user-%s', lpad(i::text, 5, '0')), format('user-%s', lpad(i::text, 5, '0')), format('user-%s', lpad(i::text, 5, '0')), '[REDACTED]', '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z' FROM generate_series(0, 10000) AS g(i)").await;

        let users = db.list_users().await.expect("list users");
        assert_eq!(users.len(), 10_000);
    }

    #[tokio::test]
    async fn list_registered_clients_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO clients (id, name, address, last_seen) SELECT format('client-%s', lpad(i::text, 5, '0')), 'bounded client', '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z' FROM generate_series(0, 10000) AS g(i)").await;

        let clients = db.list_registered_clients().await.expect("list clients");
        assert_eq!(clients.len(), 10_000);
    }

    #[tokio::test]
    async fn get_registered_client_reads_one_row_and_matches_the_list() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO clients (id, name, address, last_seen) VALUES ('one', 'One', '10.0.0.1', '2026-10-01T00:00:00Z'), ('two', 'Two', '10.0.0.2', '2026-10-02T00:00:00Z')").await;

        let two = db.get_registered_client("two").await.expect("get").expect("client two");
        let listed = db.list_registered_clients().await.expect("list");
        let from_list = listed.iter().find(|row| row.0 == "two").expect("listed");
        assert_eq!((&two.0, &two.1, &two.2, &two.13), (&from_list.0, &from_list.1, &from_list.2, &from_list.13));
        assert_eq!(two.1, "Two");
        assert!(two.22.is_none() && two.23.is_none(), "untagged clients stay NULL");
        assert!(db.get_registered_client("missing").await.expect("get").is_none());
    }

    #[tokio::test]
    async fn migration_0032_adds_client_site_and_building_tags() {
        let db = crate::test_db::store().await;
        let columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'clients' AND column_name IN ('site', 'building') ORDER BY column_name",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(columns, vec!["building".to_string(), "site".to_string()]);
        let index: String = db
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT indexdef FROM pg_indexes WHERE indexname = 'idx_clients_site'",
                &[],
            )
            .await
            .expect("site index")
            .get(0);
        assert!(index.contains("site"), "{index}");
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert!(versions.iter().any(|version| version == "0032_client_site_tags"));
        assert!(versions.iter().any(|version| version == "0033_client_command_history"));
        assert!(versions.iter().any(|version| version == "0034_content_expiry"));
        assert!(versions.iter().any(|version| version == "0035_client_display_health"));
        assert!(versions.iter().any(|version| version == "0036_client_diagnostics_bundles"));
        assert!(versions.iter().any(|version| version == "0037_client_update_rings"));
        assert!(versions.iter().any(|version| version == "0038_client_update_results"));
        assert!(versions.iter().any(|version| version == "0039_client_prefetch_status"));
        assert!(versions.iter().any(|version| version == "0040_emergency_alerts"));
        assert!(versions.iter().any(|version| version == "0041_emergency_webhooks"));
        assert!(versions.iter().any(|version| version == "0042_user_scopes"));
        assert!(versions.iter().any(|version| version == "0043_layout_approvals"));
        assert!(versions.iter().any(|version| version == "0044_emergency_cap_feeds"));
        let health_columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_name='client_displays' AND column_name IN ('health','health_since','watchdog_last_recovery','watchdog_static','watchdog_reason') ORDER BY column_name",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(
            health_columns,
            vec![
                "health",
                "health_since",
                "watchdog_last_recovery",
                "watchdog_reason",
                "watchdog_static"
            ]
        );
        let columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_name IN ('layouts','layout_set_entries') AND column_name IN ('publish_at','expires_at') ORDER BY table_name, column_name",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(columns, vec!["expires_at", "publish_at", "expires_at", "publish_at"]);
    }

    #[tokio::test]
    async fn client_site_tags_can_be_set_cleared_and_hinted_without_overwrite() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO clients (id, name, address, last_seen) VALUES ('kiosk-a', 'Lobby', '10.0.0.1', '2026-10-01T00:00:00Z'), ('kiosk-b', 'Hall', '10.0.0.2', '2026-10-01T00:00:00Z')").await;

        assert!(db.set_client_site_tags("kiosk-a", Some("HQ"), Some("West")).await.unwrap());
        assert_eq!(
            db.get_client_site_tags("kiosk-a").await.unwrap(),
            Some((Some("HQ".into()), Some("West".into())))
        );
        let listed = db.list_registered_clients().await.unwrap();
        let row = listed.iter().find(|row| row.0 == "kiosk-a").unwrap();
        assert_eq!(row.22.as_deref(), Some("HQ"));
        assert_eq!(row.23.as_deref(), Some("West"));

        assert!(db.apply_client_site_hint("kiosk-a", "Campus").await.unwrap() == false);
        assert_eq!(
            db.get_client_site_tags("kiosk-a").await.unwrap().unwrap().0.as_deref(),
            Some("HQ"),
            "heartbeat hint must not overwrite an admin-assigned site"
        );

        assert!(db.apply_client_site_hint("kiosk-b", "Campus").await.unwrap());
        assert_eq!(
            db.get_client_site_tags("kiosk-b").await.unwrap(),
            Some((Some("Campus".into()), None))
        );
        assert!(!db.apply_client_site_hint("kiosk-b", "Other").await.unwrap());
        assert_eq!(
            db.get_client_site_tags("kiosk-b").await.unwrap().unwrap().0.as_deref(),
            Some("Campus")
        );

        assert!(db.set_client_site_tags("kiosk-a", None, None).await.unwrap());
        assert_eq!(
            db.get_client_site_tags("kiosk-a").await.unwrap(),
            Some((None, None))
        );
        assert!(!db.set_client_site_tags("missing", Some("HQ"), None).await.unwrap());
    }

    #[tokio::test]
    async fn legacy_esign_migrations_stay_in_the_ledger_and_upgrades_rerun_cleanly() {
        // The built-in e-sign add-on was removed in 0.1.20; its migrations are kept so fresh installs and
        // upgraded servers share one history, and its tables are left alone (never dropped on upgrade).
        let url = crate::test_db::fresh_url().await;
        let db = crate::postgres::PostgresStore::connect_url(&url).await.expect("open");
        let versions = |rows: Vec<tokio_postgres::Row>| rows.iter().map(|r| r.get::<_, String>(0)).collect::<Vec<_>>();
        let before = versions(db.db().await.unwrap().query("SELECT version FROM schema_migrations ORDER BY version", &[]).await.unwrap());
        for v in crate::postgres::LEGACY_ESIGN_MIGRATIONS {
            assert!(before.iter().any(|x| x == v), "{v} missing from {before:?}");
        }
        assert!(before.iter().any(|x| x == "0014_layout_destinations"));
        let tables: i64 = db.db().await.unwrap()
            .query_one("SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name LIKE 'esign\\_%'", &[])
            .await.unwrap().get(0);
        assert_eq!(tables, 17, "the legacy tables exist (empty) on a fresh install too");
        // An upgraded server (like one that ran 0.1.18, its e-sign tables emptied) starts again: nothing re-runs or breaks.
        db.db().await.unwrap().batch_execute("TRUNCATE esign_audit, esign_settings; INSERT INTO destination_settings (key, value_json, updated_at, updated_by) VALUES ('esign_bridge', '{}', '2026-12-07T00:00:00Z', NULL)").await.unwrap();
        crate::postgres::apply_initial_schema_at(&url).await.expect("re-run on an upgraded database");
        crate::postgres::apply_initial_schema_at(&url).await.expect("and again");
        let after = versions(db.db().await.unwrap().query("SELECT version FROM schema_migrations ORDER BY version", &[]).await.unwrap());
        assert_eq!(before, after);
        let kept: i64 = db.db().await.unwrap().query_one("SELECT COUNT(*) FROM destination_settings WHERE key = 'esign_bridge'", &[]).await.unwrap().get(0);
        assert_eq!(kept, 1, "the bridge pairing is untouched");
    }

    #[tokio::test]
    async fn signer_email_lookups_have_a_lowercase_index() {
        let db = crate::test_db::store().await;
        let row = db.db().await.unwrap()
            .query_one("SELECT indexdef FROM pg_indexes WHERE indexname = 'idx_esign_signers_email_lower'", &[])
            .await
            .expect("index exists");
        let def: String = row.get(0);
        assert!(def.contains("lower(email)"), "{def}");
    }

    #[tokio::test]
    async fn list_news_feeds_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO news_feeds (url) SELECT format('https://example.invalid/feed-%s.xml', lpad(i::text, 4, '0')) FROM generate_series(0, 4096) AS g(i)").await;

        let feeds = db.list_news_feeds().await.expect("list news feeds");
        assert_eq!(feeds.len(), 4_096);
    }

    #[tokio::test]
    async fn list_templates_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO templates (id, name, layout_json, created_at) SELECT format('template-%s', lpad(i::text, 4, '0')), 'bounded template', '{}', '2026-10-01T00:00:00Z' FROM generate_series(0, 4096) AS g(i)").await;

        let templates = db.list_templates().await.expect("list templates");
        assert_eq!(templates.len(), 4_096);
    }

    #[tokio::test]
    async fn list_backups_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO backups (id, name, created_at, file_path, size_bytes) SELECT format('backup-%s', lpad(i::text, 4, '0')), 'bounded backup', '2026-10-01T00:00:00Z', '/var/lib/screentra/backups/placeholder', 0 FROM generate_series(0, 4096) AS g(i)").await;

        let backups = db.list_backups().await.expect("list backups");
        assert_eq!(backups.len(), 4_096);
    }

    #[tokio::test]
    async fn list_schedules_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO schedules (id, display, day_of_week, start_time, end_time, created_at) SELECT format('schedule-%s', lpad(i::text, 5, '0')), 'all', -1, '00:00', '23:59', '2026-10-01T00:00:00Z' FROM generate_series(0, 10000) AS g(i)").await;

        let schedules = db.list_schedules().await.expect("list schedules");
        assert_eq!(schedules.len(), 10_000);
    }

    #[tokio::test]
    async fn publish_scene_assignments_rejects_oversized_assignment_lists() {
        let db = crate::test_db::store().await;
        let assignments: Vec<(i64, Option<String>)> = (0..10_001)
            .map(|display_index| (display_index as i64, None))
            .collect();
        let result = db.publish_scene_assignments("client-bound", &assignments).await;
        let error = result.expect_err("oversized scene publish list should fail");
        assert!(error.contains("too many scene assignments"));
    }

    #[tokio::test]
    async fn save_scene_rejects_oversized_assignment_lists() {
        let db = crate::test_db::store().await;
        let assignments: Vec<(i64, Option<String>)> = (0..10_001)
            .map(|display_index| (display_index as i64, None))
            .collect();
        let result = db.save_scene(
            "scene-bound",
            "bounded scene",
            None,
            "2026-10-24T00:00:00Z",
            &assignments,
            false,
        ).await;
        let error = result.expect_err("oversized scene assignment list should fail");
        assert!(error.contains("too many scene assignments"));
    }

    #[tokio::test]
    async fn list_scene_ids_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO scenes (id, name, description, created_at, updated_at) SELECT format('scene-%s', lpad(i::text, 5, '0')), 'bounded scene', NULL, '2026-10-01T00:00:00Z', format('2026-10-01T00:%s:00Z', lpad((i % 60)::text, 2, '0')) FROM generate_series(0, 10000) AS g(i)").await;

        let scene_ids = db.list_scene_ids().await.expect("list scene ids");
        assert_eq!(scene_ids.len(), 10_000);
    }

    #[tokio::test]
    async fn list_layout_sets_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO layout_sets (id, name, shuffle, dwell_secs, created_at, updated_at) SELECT format('layout-set-%s', lpad(i::text, 4, '0')), 'bounded layout set', false, 30, '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z' FROM generate_series(0, 4096) AS g(i)").await;

        let layout_sets = db.list_layout_sets().await.expect("list layout sets");
        assert_eq!(layout_sets.len(), 4_096);
    }

    #[tokio::test]
    async fn list_widget_presets_is_bounded() {
        let db = crate::test_db::store().await;
        for index in 0..4_097 {
            db.create_widget_preset(
                &format!("preset-{index:04}"),
                "bounded preset",
                "weather",
                "{}",
                "2026-10-01T00:00:00Z",
            ).await
            .expect("insert widget preset");
        }

        let presets = db.list_widget_presets(None).await.expect("list widget presets");
        assert_eq!(presets.len(), 4_096);
    }

    #[tokio::test]
    async fn list_client_admin_users_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO clients (id, name, address, role, enrolled, last_seen) VALUES ('admin-list-client', 'client', '127.0.0.1', 'player', true, '2026-10-01T00:00:00Z');
            INSERT INTO users (id, username, display_name, role, password_hash, active, created_at, updated_at) SELECT format('admin-%s', lpad(i::text, 5, '0')), format('admin-%s', lpad(i::text, 5, '0')), 'Admin', 'admin', 'hash', true, '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z' FROM generate_series(0, 10000) AS g(i)").await;

        let (_, users) = db
            .list_client_admin_users("admin-list-client").await
            .expect("list client admin users")
            .expect("client exists");
        assert_eq!(users.len(), 10_000);
    }

    #[tokio::test]
    async fn interactive_submission_mutation_ids_are_bounded() {
        let db = crate::test_db::store().await;
        let ids = vec![1_i64; 10_001];
        let error = db
            .update_interactive_submission_sync_status(&ids, "synced", None, None).await
            .expect_err("oversized sync update should fail");
        assert!(error.contains("too many interactive submission ids"));
        let error = db
            .delete_interactive_submissions(&ids).await
            .expect_err("oversized deletion should fail");
        assert!(error.contains("too many interactive submission ids"));
    }

    #[tokio::test]
    async fn list_interactive_submissions_is_bounded() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO interactive_submissions (client_id, widget_id, widget_type, payload_json, collected_at, received_at) SELECT 'bounded-client', format('widget-%s', lpad(i::text, 5, '0')), 'button', '{}', '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z' FROM generate_series(0, 10000) AS g(i)").await;

        let rows = db
            .list_interactive_submissions(i64::MAX, None, None, None).await
            .expect("list interactive submissions");
        assert_eq!(rows.len(), 10_000);
    }

    #[tokio::test]
    async fn register_client_persists_display_identity_and_keeps_it_when_omitted() {
        let db = crate::test_db::store().await;
        let client = ClientRegistration {
            id: "gpu-client".into(), name: "GPU client".into(), address: "127.0.0.1".into(), role: "player".into(),
            version: None, uptime_seconds: None, cpu_usage: None, cpu_temp: None, memory_used: None, memory_total: None,
            disk_used: None, disk_total: None, active_layout_id: None, last_seen: "2026-12-07T00:00:00Z".into(),
            last_command_result: None, last_command_at: None, installer_detected_max_displays: None,
            touch_binding: None, theme: None, max_displays: None, client_auth_token_hash: None,
        };
        let mut display = ClientDisplayRegistration {
            display_index: 0, connector: Some("HDMI-A-1".into()), label: Some("Lobby".into()), width: Some(1920),
            height: Some(1080), refresh_rate: Some(60.0), enabled: Some(true), last_error: None,
            display_key: Some("edid:abc123".into()), gpu: Some("Intel UHD 630".into()),
            gpu_driver: Some("i915".into()), drm_device: Some("/dev/dri/card0".into()),
        };
        db.register_client(&client, std::slice::from_ref(&display)).await.expect("first registration");
        let (_, _, displays) = db.list_client_displays("gpu-client").await.expect("list displays");
        assert_eq!(displays[0].display_key.as_deref(), Some("edid:abc123"));
        assert_eq!(displays[0].gpu.as_deref(), Some("Intel UHD 630"));
        assert_eq!(displays[0].gpu_driver.as_deref(), Some("i915"));
        assert_eq!(displays[0].drm_device.as_deref(), Some("/dev/dri/card0"));
        // An older player that does not send the identity fields must not erase them.
        display.display_key = None;
        display.gpu = None;
        display.gpu_driver = None;
        display.drm_device = None;
        db.register_client(&client, std::slice::from_ref(&display)).await.expect("second registration");
        let (_, _, displays) = db.list_client_displays("gpu-client").await.expect("list displays");
        assert_eq!(displays[0].display_key.as_deref(), Some("edid:abc123"));
        assert_eq!(displays[0].drm_device.as_deref(), Some("/dev/dri/card0"));
    }

    #[tokio::test]
    async fn unknown_widget_type_falls_back_to_text_instead_of_breaking_the_layout() {
        let db = crate::test_db::store().await;
        sql(&db, "INSERT INTO layouts (id,name,interactive,page_type,timing_mode,duration,shuffle,canvas_orientation,items,created_at,updated_at) VALUES ('odd-layout','Odd',false,'single','global',15,false,'landscape','[]','2026-12-07T00:00:00Z','2026-12-07T00:00:00Z');
             INSERT INTO widgets (id,layout_id,widget_type,x,y,w,h,z,props) VALUES
               ('w-known','odd-layout','clock',1,1,10,10,1,'{}'),
               ('w-legacy','odd-layout','checkboxlist',1,1,10,10,2,'{}'),
               ('w-future','odd-layout','hologram',1,1,10,10,3,'{\"text\":\"hi\"}')").await;
        let layout = db.get_layout("odd-layout").await.expect("layout must still load").expect("layout exists");
        assert_eq!(layout.widgets.len(), 3);
        assert_eq!(layout.widgets[0].widget_type, WidgetType::Clock);
        assert_eq!(layout.widgets[1].widget_type, WidgetType::CheckboxList);
        assert_eq!(layout.widgets[2].widget_type, WidgetType::Text);
        assert_eq!(layout.widgets[2].props["unknown_widget_type"], "hologram");
        assert_eq!(layout.widgets[2].props["text"], "hi");
        assert!(db.list_layouts().await.expect("list layouts").iter().any(|item| item.id == "odd-layout"));
    }

    #[tokio::test]
    async fn store_recovers_after_its_connections_are_killed() {
        let db = crate::test_db::store().await;
        db.create_user("u1", "first", "First", "admin", "hash", true, "2026-12-07T00:00:00Z").await.expect("create user");
        // Simulate a PostgreSQL restart / dropped link: terminate every backend of this database
        // from an independent connection.
        let killer = crate::test_db::store().await;
        let killer_conn = killer.db().await.expect("killer connection");
        let target_db: String = db.db().await.expect("conn").query_one("SELECT current_database()", &[]).await.expect("db name").get(0);
        killer_conn
            .execute("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname=$1 AND pid<>pg_backend_pid()", &[&target_db])
            .await
            .expect("terminate backends");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // The pool drops the dead connections and opens fresh ones.
        let mut recovered = false;
        for _ in 0..3 {
            if db.list_users().await.map(|users| users.len() == 1).unwrap_or(false) {
                recovered = true;
                break;
            }
        }
        assert!(recovered, "store did not recover after its connections were terminated");
        assert_eq!(count(&db, "SELECT count(*) FROM users").await, 1);
    }

    #[tokio::test]
    async fn client_command_history_migration_creates_indexes_and_keeps_legacy_slot() {
        let db = crate::test_db::store().await;
        let tables: i64 = db
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = 'client_command_log'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tables, 1);
        let history_index: String = db
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT indexdef FROM pg_indexes WHERE indexname = 'idx_client_command_log_client_requested'",
                &[],
            )
            .await
            .expect("history index")
            .get(0);
        assert!(history_index.contains("client_id"), "{history_index}");
        let pending_index: String = db
            .db()
            .await
            .unwrap()
            .query_one(
                "SELECT indexdef FROM pg_indexes WHERE indexname = 'idx_client_command_log_pending'",
                &[],
            )
            .await
            .expect("pending index")
            .get(0);
        assert!(pending_index.contains("finished_at"), "{pending_index}");
        sql(
            &db,
            "INSERT INTO clients (id, name, address, last_seen) VALUES ('cmd-mig', 'Cmd', '127.0.0.1', '2026-10-01T00:00:00Z')",
        )
        .await;
        db.queue_client_command("cmd-mig", "reload_layout", None, &chrono::Utc::now().to_rfc3339(), Some("test"))
            .await
            .expect("queue");
        assert!(db.get_client_command("cmd-mig").await.unwrap().is_some());
        let history = db.list_client_command_history("cmd-mig", 10).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].action, "reload_layout");
    }

    #[tokio::test]
    async fn client_command_history_fifo_delivery_and_result_correlation() {
        let db = crate::test_db::store().await;
        sql(
            &db,
            "INSERT INTO clients (id, name, address, last_seen) VALUES ('cmd-fifo', 'Cmd', '127.0.0.1', '2026-10-01T00:00:00Z')",
        )
        .await;
        let first_at = chrono::Utc::now().to_rfc3339();
        let second_at = (chrono::Utc::now() + chrono::Duration::seconds(1)).to_rfc3339();
        let claim_at = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339();
        let first_id = db
            .queue_client_command_with_ttl("cmd-fifo", "reload_layout", None, &first_at, Some("admin"), 600)
            .await
            .unwrap();
        let second_id = db
            .queue_client_command_with_ttl("cmd-fifo", "refresh_cache", None, &second_at, Some("admin"), 600)
            .await
            .unwrap();
        let slot = db.get_client_command("cmd-fifo").await.unwrap().unwrap();
        assert_eq!(slot.1, "reload_layout");
        let claimed = db
            .claim_next_client_command("cmd-fifo", &claim_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, first_id);
        assert!(claimed.delivered_at.is_some());
        db.ack_client_command("cmd-fifo").await.unwrap();
        db.finish_client_command_result(
            "cmd-fifo",
            Some(&first_id),
            true,
            r#"{"action":"reload_layout","ok":true}"#,
            &claim_at,
        )
        .await
        .unwrap();
        let claimed_second = db
            .claim_next_client_command("cmd-fifo", &claim_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed_second.id, second_id);
        db.ack_client_command("cmd-fifo").await.unwrap();
        db.finish_client_command_result(
            "cmd-fifo",
            None,
            false,
            r#"{"action":"refresh_cache","ok":false}"#,
            &claim_at,
        )
        .await
        .unwrap();
        let history = db.list_client_command_history("cmd-fifo", 10).await.unwrap();
        assert_eq!(history[0].id, second_id);
        assert_eq!(history[0].ok, Some(false));
        assert_eq!(history[1].id, first_id);
        assert_eq!(history[1].ok, Some(true));
        assert!(!db
            .cancel_queued_client_command("cmd-fifo", &first_id, &claim_at)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn migration_0048_converts_line_widgets_to_shape_line_mode() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(versions.iter().any(|v| v == "0048_line_widget_to_shape"), "{versions:?}");
        sql(
            &db,
            "INSERT INTO layouts (id, name, interactive, page_type, timing_mode, duration, shuffle, canvas_orientation, items, created_at, updated_at)
             VALUES ('lay-line', 'Line layout', false, 'single', 'global', 15, false, 'landscape', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, z, props)
             VALUES ('w-line', 'lay-line', 'line', 8, 20, 84, 4, 1, '{\"color\":\"#112233\"}');",
        )
        .await;
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0048_line_widget_to_shape.sql"))
            .await
            .expect("0048 is idempotent");
        let row = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT widget_type, props FROM widgets WHERE id='w-line'", &[])
            .await
            .unwrap();
        let widget_type: String = row.get(0);
        let props: String = row.get(1);
        assert_eq!(widget_type, "rectangle");
        let props: serde_json::Value = serde_json::from_str(&props).unwrap();
        assert_eq!(props["shape_mode"], "line");
        assert_eq!(props["color"], "#112233");
        assert_eq!(props["line_orientation"], "horizontal");
    }

    #[tokio::test]
    async fn migration_0049_repairs_converted_line_color_only_when_snapshot_proves_it() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0049_repair_converted_line_color"),
            "{versions:?}"
        );
        sql(
            &db,
            "INSERT INTO layouts (id, name, interactive, page_type, timing_mode, duration, shuffle, canvas_orientation, items, created_at, updated_at, kind)
             VALUES
               ('lay-repair', 'Label', false, 'single', 'global', 15, false, 'landscape', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'label'),
               ('lay-white', 'White label', false, 'single', 'global', 15, false, 'landscape', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'label'),
               ('lay-nosnap', 'No snapshot', false, 'single', 'global', 15, false, 'landscape', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'label');
             INSERT INTO label_templates (layout_id, rotation, length_mode, monochrome_preview, options_json, created_at, updated_at)
             VALUES
               ('lay-repair', 0, 'fixed', true, '{\"legacy_label_snapshot\":{\"widgets\":[{\"id\":\"w-missing\",\"widget_type\":\"line\",\"props\":{}}],\"bindings\":[]}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
               ('lay-white', 0, 'fixed', true, '{\"legacy_label_snapshot\":{\"widgets\":[{\"id\":\"w-white\",\"widget_type\":\"divider\",\"props\":{\"color\":\"#ffffff\"}}],\"bindings\":[]}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
               ('lay-nosnap', 0, 'fixed', true, '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, z, props)
             VALUES
               ('w-missing', 'lay-repair', 'rectangle', 8, 20, 84, 2, 1, '{\"shape_mode\":\"line\",\"shape\":\"line\",\"color\":\"#ffffff\",\"line_thickness\":3}'),
               ('w-white', 'lay-white', 'rectangle', 8, 20, 84, 2, 1, '{\"shape_mode\":\"line\",\"shape\":\"line\",\"color\":\"#ffffff\",\"line_thickness\":3}'),
               ('w-nosnap', 'lay-nosnap', 'rectangle', 8, 20, 84, 2, 1, '{\"shape_mode\":\"line\",\"shape\":\"line\",\"color\":\"#ffffff\",\"line_thickness\":3}');",
        )
        .await;
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0049_repair_converted_line_color.sql"))
            .await
            .expect("0049 repair");
        let color = |id: &str| id.to_string();
        let _ = color;
        let repaired: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT props FROM widgets WHERE id='w-missing'", &[])
            .await
            .unwrap()
            .get(0);
        let kept_white: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT props FROM widgets WHERE id='w-white'", &[])
            .await
            .unwrap()
            .get(0);
        let no_proof: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT props FROM widgets WHERE id='w-nosnap'", &[])
            .await
            .unwrap()
            .get(0);
        let repaired: serde_json::Value = serde_json::from_str(&repaired).unwrap();
        let kept_white: serde_json::Value = serde_json::from_str(&kept_white).unwrap();
        let no_proof: serde_json::Value = serde_json::from_str(&no_proof).unwrap();
        assert_eq!(repaired["color"], "#000000");
        assert_eq!(kept_white["color"], "#ffffff");
        assert_eq!(no_proof["color"], "#ffffff");
    }

    #[tokio::test]
    async fn migration_0050_converts_news_widgets_to_embed_rss() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0050_news_widget_to_embed_rss"),
            "{versions:?}"
        );
        sql(
            &db,
            "INSERT INTO layouts (id, name, interactive, page_type, timing_mode, duration, shuffle, canvas_orientation, items, created_at, updated_at)
             VALUES ('lay-news', 'News layout', false, 'single', 'global', 15, false, 'landscape', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, z, props)
             VALUES ('w-news', 'lay-news', 'news', 5, 80, 90, 10, 1, '{\"feedUrl\":\"https://example.com/feed.xml\",\"speed\":\"fast\",\"font_family\":\"serif\",\"rotation\":5,\"preset\":\"tpl-news\",\"cache_seconds\":45}');
             INSERT INTO widget_presets (id, name, widget_type, props_json, created_at, updated_at, is_builtin)
             VALUES ('tpl-news', 'Lobby news', 'news', '{\"feedUrl\":\"https://example.com/feed.xml\",\"speed\":\"slow\",\"template_elements\":[]}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', false);
             INSERT INTO layout_revisions (layout_id, revision, snapshot, created_at)
             VALUES ('lay-news', 1, '{\"widgets\":[{\"id\":\"w-news\",\"widget_type\":\"news\",\"x\":5,\"y\":80,\"w\":90,\"h\":10,\"z\":1,\"props\":{\"feedUrl\":\"https://example.com/feed.xml\",\"speed\":\"fast\"}}]}', '2026-01-01T00:00:00Z');",
        )
        .await;
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0050_news_widget_to_embed_rss.sql"))
            .await
            .expect("0050 is idempotent");
        let row = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT widget_type, props FROM widgets WHERE id='w-news'", &[])
            .await
            .unwrap();
        let widget_type: String = row.get(0);
        let props: String = row.get(1);
        assert_eq!(widget_type, "webpage");
        let props: serde_json::Value = serde_json::from_str(&props).unwrap();
        assert_eq!(props["web_type"], "rss");
        assert_eq!(props["feedUrl"], "https://example.com/feed.xml");
        assert_eq!(props["speed"], "fast");
        assert_eq!(props["font_family"], "serif");
        assert_eq!(props["preset"], "tpl-news");
        assert_eq!(props["cache_seconds"], 45);
        assert!(props.get("url").is_none(), "feed URL must not be copied onto url");
        let preset = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT widget_type, props_json FROM widget_presets WHERE id='tpl-news'", &[])
            .await
            .unwrap();
        let preset_type: String = preset.get(0);
        let preset_props: String = preset.get(1);
        assert_eq!(preset_type, "webpage");
        let preset_props: serde_json::Value = serde_json::from_str(&preset_props).unwrap();
        assert_eq!(preset_props["web_type"], "rss");
        assert_eq!(preset_props["feedUrl"], "https://example.com/feed.xml");
        assert_eq!(preset_props["speed"], "slow");
        let snapshot: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT snapshot FROM layout_revisions WHERE layout_id='lay-news' AND revision=1", &[])
            .await
            .unwrap()
            .get(0);
        let snapshot: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
        assert_eq!(snapshot["widgets"][0]["widget_type"], "webpage");
        assert_eq!(snapshot["widgets"][0]["props"]["web_type"], "rss");
        assert_eq!(snapshot["widgets"][0]["props"]["feedUrl"], "https://example.com/feed.xml");
    }

    #[tokio::test]
    async fn migration_0051_marks_data_table_display_widgets_display_only() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0051_data_table_display_only"),
            "{versions:?}"
        );
        sql(
            &db,
            "INSERT INTO layouts (id, name, interactive, page_type, timing_mode, duration, shuffle, canvas_orientation, items, created_at, updated_at)
             VALUES
               ('lay-sheet', 'Sheet', false, 'single', 'global', 15, false, 'landscape', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
               ('lay-edit', 'Editable', true, 'single', 'global', 15, false, 'landscape', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO widgets (id, layout_id, widget_type, x, y, w, h, z, props)
             VALUES
               ('w-display', 'lay-sheet', 'data-table-display', 8, 20, 50, 33, 1, '{\"display_table_id\":\"t1\",\"display_columns\":[\"asset\"],\"color\":\"#e2e8f0\",\"font_size\":18,\"font_family\":\"Georgia, serif\"}'),
               ('w-edit', 'lay-edit', 'data-table-display', 8, 20, 50, 33, 1, '{\"editable\":true,\"display_table_id\":\"t1\",\"display_columns\":[\"asset\"]}');
             INSERT INTO layout_revisions (layout_id, revision, snapshot, created_at)
             VALUES ('lay-sheet', 1, '{\"id\":\"lay-sheet\",\"name\":\"Sheet\",\"interactive\":false,\"widgets\":[{\"id\":\"w-display\",\"widget_type\":\"data-table-display\",\"x\":8,\"y\":20,\"w\":50,\"h\":33,\"z\":1,\"props\":{\"display_columns\":[\"asset\"],\"color\":\"#e2e8f0\"}}]}', '2026-01-01T00:00:00Z');",
        )
        .await;
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0051_data_table_display_only.sql"))
            .await
            .expect("0051 is idempotent");
        let display_props: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT props FROM widgets WHERE id='w-display'", &[])
            .await
            .unwrap()
            .get(0);
        let edit_props: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT props FROM widgets WHERE id='w-edit'", &[])
            .await
            .unwrap()
            .get(0);
        let display_props: serde_json::Value = serde_json::from_str(&display_props).unwrap();
        let edit_props: serde_json::Value = serde_json::from_str(&edit_props).unwrap();
        assert_eq!(display_props["display_only"], true);
        assert_eq!(display_props["editable"], false);
        assert_eq!(display_props["color"], "#e2e8f0");
        assert_eq!(display_props["font_size"], 18);
        assert_eq!(display_props["font_family"], "Georgia, serif");
        assert_eq!(edit_props["display_only"], false);
        assert_eq!(edit_props["editable"], true);
        let snapshot: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT snapshot FROM layout_revisions WHERE layout_id='lay-sheet'", &[])
            .await
            .unwrap()
            .get(0);
        let snapshot: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
        assert_eq!(snapshot["widgets"][0]["widget_type"], "data-table-display");
        assert_eq!(snapshot["widgets"][0]["props"]["display_only"], true);
        assert_eq!(snapshot["widgets"][0]["props"]["color"], "#e2e8f0");
    }

    #[tokio::test]
    async fn migration_0052_defaults_existing_printers_to_ql() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0052_printer_kind"),
            "{versions:?}"
        );

        sql(
            &db,
            "INSERT INTO clients (id, name, address, last_seen, enrolled)
             VALUES ('print-kind-client', 'Kind kiosk', '127.0.0.1', '2026-01-01T00:00:00Z', true);
             INSERT INTO printers (id, client_id, connection, model, serial, status, auto_cut, cut_every, enabled, created_at, updated_at)
             VALUES ('printer-kind-ql', 'print-kind-client', 'usb', 'QL-800', 'KINDSERIAL', 'ready', true, 1, true, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
        )
        .await;
        let kind: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT kind FROM printers WHERE id='printer-kind-ql'", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(kind, "ql");

        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0052_printer_kind.sql"))
            .await
            .expect("0052 is idempotent");
        let kind_again: String = db
            .db()
            .await
            .unwrap()
            .query_one("SELECT kind FROM printers WHERE id='printer-kind-ql'", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(kind_again, "ql");

        let rejected = db
            .db()
            .await
            .unwrap()
            .execute("UPDATE printers SET kind='laser' WHERE id='printer-kind-ql'", &[])
            .await;
        assert!(rejected.is_err(), "kind must be ql or standard");
    }

    #[tokio::test]
    async fn upgrade_from_0051_marks_existing_ql_printers() {
        let url = crate::test_db::empty_url().await;
        crate::test_db::apply_migrations_through(&url, "0051_data_table_display_only")
            .await
            .expect("migrate through 0051");
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .expect("connect upgrade db");
        let task = tokio::spawn(connection);
        client
            .batch_execute(
                "INSERT INTO clients (id, name, address, last_seen, enrolled)
                 VALUES ('upgrade-print-client', 'Upgrade kiosk', '127.0.0.1', '2026-01-01T00:00:00Z', true);
                 INSERT INTO printers (id, client_id, connection, vendor_id, product_id, model, serial, status, auto_cut, cut_every, scale_to_fit, enabled, created_at, updated_at)
                 VALUES ('upgrade-printer', 'upgrade-print-client', 'usb', '04f9', '209d', 'QL-800', 'UPGRADESERIAL', 'ready', true, 2, true, true, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
            )
            .await
            .expect("seed pre-kind printer");
        drop(client);
        let _ = task.await;

        crate::postgres::apply_initial_schema_at(&url)
            .await
            .expect("apply 0052");
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .expect("reconnect upgrade db");
        let task = tokio::spawn(connection);
        let row = client
            .query_one(
                "SELECT kind, model, serial, cut_every, scale_to_fit FROM printers WHERE id='upgrade-printer'",
                &[],
            )
            .await
            .expect("upgraded printer");
        let kind: String = row.get(0);
        let model: String = row.get(1);
        let serial: String = row.get(2);
        let cut_every: i64 = row.get(3);
        let scale_to_fit: bool = row.get(4);
        assert_eq!(kind, "ql");
        assert_eq!(model, "QL-800");
        assert_eq!(serial, "UPGRADESERIAL");
        assert_eq!(cut_every, 2);
        assert!(scale_to_fit);
        drop(client);
        let _ = task.await;
    }

    #[tokio::test]
    async fn migration_0053_adds_page_sheet_geometry_columns() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0053_page_sheet_sizes"),
            "{versions:?}"
        );
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0053_page_sheet_sizes.sql"))
            .await
            .expect("0053 is idempotent");
        let columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_name='label_sizes' AND column_name IN ('page_size','page_width_mm','page_length_mm','sheet_rows','sheet_columns','pitch_x_mm','pitch_y_mm','page_margin_top_mm','page_margin_left_mm') ORDER BY column_name",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(columns.len(), 9, "{columns:?}");
    }

    #[tokio::test]
    async fn migration_0054_adds_printer_capability_columns() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0054_printer_capabilities"),
            "{versions:?}"
        );
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0054_printer_capabilities.sql"))
            .await
            .expect("0054 is idempotent");
        let columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_name='printers' AND column_name IN ('uri','capabilities_json','default_media','cups_queue','color_supported','duplex_supported') ORDER BY column_name",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(columns.len(), 6, "{columns:?}");
    }

    #[tokio::test]
    async fn migration_0055_adds_standard_print_job_columns() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0055_standard_print_jobs"),
            "{versions:?}"
        );
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0055_standard_print_jobs.sql"))
            .await
            .expect("0055 is idempotent");
        let columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE (table_name='printers' AND column_name='sheet_cursor') OR (table_name='print_jobs' AND column_name IN ('document_kind','start_index')) OR (table_name='print_settings' AND column_name='standard_job_ttl_seconds') ORDER BY column_name",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(columns.len(), 4, "{columns:?}");
    }

    #[tokio::test]
    async fn migration_0056_adds_printer_color_toggle() {
        let db = crate::test_db::store().await;
        let versions: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query("SELECT version FROM schema_migrations ORDER BY version", &[])
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            versions.iter().any(|v| v == "0056_printer_color_toggle"),
            "{versions:?}"
        );
        db.db()
            .await
            .unwrap()
            .batch_execute(include_str!("../migrations/postgres/0056_printer_color_toggle.sql"))
            .await
            .expect("0056 is idempotent");
        let columns: Vec<String> = db
            .db()
            .await
            .unwrap()
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_name='printers' AND column_name='print_color'",
                &[],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(columns, vec!["print_color".to_string()]);
    }

    #[test]
    fn pool_size_is_bounded() {
        assert_eq!(super::pool_size_from(None), super::DEFAULT_POOL_SIZE);
        assert_eq!(super::pool_size_from(Some("4".into())), 4);
        assert_eq!(super::pool_size_from(Some("0".into())), super::DEFAULT_POOL_SIZE);
        assert_eq!(super::pool_size_from(Some("9999".into())), super::DEFAULT_POOL_SIZE);
        assert_eq!(super::pool_size_from(Some("x".into())), super::DEFAULT_POOL_SIZE);
    }

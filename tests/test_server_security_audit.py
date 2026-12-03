from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]


class ServerSecurityAuditTests(unittest.TestCase):
    def test_initial_setup_does_not_return_raw_repository_errors(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        marker = 'async fn create_initial_admin('
        start = source.index(marker)
        end = source.index('\n#[derive(Debug, Serialize)]', start)
        block = source[start:end]
        self.assertIn('else {\n                internal_server_error()\n            }', block)
        self.assertNotIn('StatusCode::INTERNAL_SERVER_ERROR, e', block)

    def test_client_diagnostics_errors_are_opaque(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        start = source.index('async fn save_client_diagnostics(')
        end = source.index('async fn list_client_diagnostics(', start)
        block = source[start:end]
        self.assertIn('std::fs::write(&dest, &body_bytes).map_err(|_| internal_server_error())?', block)
        self.assertNotIn('dest.display()', block)

    def test_layout_folder_repository_errors_are_opaque(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        start = source.index('async fn create_layout_folder(')
        end = source.index('async fn list_layouts(', start)
        block = source[start:end]
        self.assertNotIn('map_err(|e| (StatusCode::BAD_REQUEST, e))?', block)
        self.assertNotIn('map_err(|e| (StatusCode::CONFLICT, e))?', block)

    def test_privileged_and_player_error_responses_are_opaque(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        for marker, end_marker in (
            ('async fn create_user(', 'async fn update_user('),
            ('async fn update_user(', 'async fn delete_user('),
            ('async fn get_client_command(', 'async fn clear_client_command('),
            ('async fn acknowledge_client_command(', 'async fn register_client('),
        ):
            start = source.index(marker)
            end = source.index(end_marker, start)
            block = source[start:end]
            self.assertNotIn('StatusCode::INTERNAL_SERVER_ERROR, e', block, marker)
            self.assertNotIn('StatusCode::INTERNAL_SERVER_ERROR, error', block, marker)

    def test_interactive_submission_payload_errors_are_opaque(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        start = source.index('async fn post_interactive_submission_handler(')
        end = source.index('\n\n#[derive(serde::Deserialize, Default)]', start)
        block = source[start:end]
        self.assertIn('validate_payload(widget_type, &payload.payload)\n        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid payload".to_string()))?', block)
        self.assertNotIn('validate_payload(widget_type, &payload.payload)\n        .map_err(|e| (StatusCode::BAD_REQUEST, e))?', block)

    def test_approval_and_external_command_errors_are_opaque(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        for marker, end_marker in (
            ('async fn create_addon_execution_approval(', 'async fn update_addon_execution_capabilities('),
            ('async fn approve_addon_execution_approval(', 'async fn revoke_addon_execution_approval('),
            ('async fn revoke_addon_execution_approval(', 'fn parse_addon_execution_target('),
            ('async fn approve_addon_execution_target(', 'async fn revoke_addon_execution_target('),
            ('async fn revoke_addon_execution_target(', 'async fn list_addon_widget_types('),
            ('async fn push_submissions_to_google_sheets(', 'async fn '),
        ):
            start = source.index(marker)
            end = source.index(end_marker, start + len(marker))
            block = source[start:end]
            self.assertNotIn('format!("Invalid approval request:', block, marker)
            self.assertNotIn('format!("Approval rejected:', block, marker)
            self.assertNotIn('format!("Revocation rejected:', block, marker)
            self.assertNotIn('format!("Target approval rejected:', block, marker)
            self.assertNotIn('format!("Target revocation rejected:', block, marker)
            self.assertNotIn('format!("Google Sheets push failed:', block, marker)
    def test_client_config_handlers_require_enrolled_token_or_admin(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        self.assertIn('pub(crate) async fn require_client_or_admin(', source)
        for marker, end_marker in (
            ('async fn get_client_config(', 'async fn get_client_update_check('),
            ('async fn get_client_display_config(', 'struct DisplayCommandRequest'),
        ):
            start = source.index(marker)
            end = source.index(end_marker, start)
            block = source[start:end]
            self.assertTrue(
                'require_client_or_admin(&repository, &auth, &id, &headers).await?' in block
                or 'require_client_or_admin_or_player(&repository, &auth, &id' in block,
                marker,
            )

        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        for marker, end_marker, forbidden in (
            ('async fn github_update_check_handler(', 'async fn github_update_settings_handler(', ('map_err(|error| (StatusCode::BAD_GATEWAY, error))',)),
        ):
            start = source.index(marker)
            end = source.index(end_marker, start + len(marker))
            for needle in forbidden:
                self.assertNotIn(needle, source[start:end], marker)

        # Phase 6 (0.1.12): the weather/traffic compatibility routes were removed; the routes answer a fixed 410
        # (no upstream or runtime detail) and the shim modules are gone.
        self.assertFalse((ROOT / 'src/weather_compat.rs').exists())
        self.assertFalse((ROOT / 'src/traffic_compat.rs').exists())
        api = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        start = api.index('async fn legacy_route_gone(')
        block = api[start:api.index('\n}\n', start)]
        for needle in ('e.message', 'error.to_string()', 'map_err'):
            self.assertNotIn(needle, block, needle)
        self.assertNotIn('weather_location_lookup', (ROOT / 'src/api.rs').read_text(encoding='utf-8'))

    def test_remaining_internal_error_details_are_opaque(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        for marker, end_marker, forbidden in (
            ('fn normalize_widget_preset_props(', 'fn widget_preset_assets_from_export(', ('Invalid widget preset props_json:',)),
            ('async fn reset_default_widget_presets(', 'async fn setup_status(', ('read default templates:', 'parse default templates:')),
        ):
            start = source.index(marker)
            end = source.index(end_marker, start + len(marker))
            for needle in forbidden:
                self.assertNotIn(needle, source[start:end], marker)

        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        for marker, end_marker, forbidden in (
            ('async fn apply_github_update_handler(', 'const MAX_STATE_BUNDLE_BYTES:', ('Err((StatusCode::INTERNAL_SERVER_ERROR, message))', 'StatusCode::BAD_GATEWAY, error')),
            ('async fn get_system_time(', 'async fn set_timezone(', ('timedatectl:', 'timedatectl show failed:')),
        ):
            start = source.index(marker)
            end = source.index(end_marker, start + len(marker))
            for needle in forbidden:
                self.assertNotIn(needle, source[start:end], marker)

        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        self.assertNotIn('StatusCode::INTERNAL_SERVER_ERROR, format!', source)
        self.assertNotIn('format!("multipart:', source)

    def test_news_refresh_does_not_return_upstream_or_feed_errors(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        start = source.index('async fn post_news_refresh(')
        end = source.index('// ── Template handlers', start)
        block = source[start:end]
        self.assertIn('"feed refresh failed"', block)
        self.assertNotIn('"url": feed.url', block)
        self.assertNotIn('"error": error', block)
    def test_news_headlines_do_not_return_stored_feed_errors(self):
        source = (ROOT / 'src/api.rs').read_text(encoding='utf-8')
        start = source.index('async fn get_news_headlines(')
        end = source.index('// Admin-only manual refresh', start)
        block = source[start:end]
        self.assertIn('"Feed unavailable"', block)
        self.assertNotIn('"last_error": row.last_error', block)


if __name__ == '__main__':
    unittest.main()
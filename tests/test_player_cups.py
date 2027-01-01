#!/usr/bin/env python3
import importlib.util
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
INSTALLER = (ROOT / 'player-client/install/player-client.sh').read_text(encoding='utf-8')
ISO_INSTALL = (ROOT / 'iso/client-install.sh').read_text(encoding='utf-8')
ISO_BUILD = (ROOT / 'iso/build-iso.sh').read_text(encoding='utf-8')
QL_UDEV = (ROOT / 'player-client/udev/99-screentra-ql-printer.rules').read_text(encoding='utf-8')

SPEC = importlib.util.spec_from_file_location(
    'screentra_player_heartbeat_cups',
    ROOT / 'player-client/scripts/screentra-player-heartbeat.py',
)
heartbeat = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(heartbeat)

CUPS_PACKAGES = (
    'cups',
    'cups-client',
    'cups-filters',
    'cups-filters-core-drivers',
    'cups-core-drivers',
    'ipp-usb',
)


class PlayerCupsInstallTests(unittest.TestCase):
    def test_debian_required_packages_include_cups_and_ipp_usb(self):
        start = INSTALLER.index('required_packages()')
        block = INSTALLER[start:INSTALLER.index('optional_packages()', start)]
        debian = block.split('debian)', 1)[1].split(';;', 1)[0]
        for package in CUPS_PACKAGES:
            self.assertIn(package, debian)
        self.assertNotIn('cups-browsed', debian)
        self.assertNotIn('avahi-daemon', debian)

    def test_cupsd_is_localhost_only_and_web_ui_is_off(self):
        self.assertIn('Listen localhost:631', INSTALLER)
        self.assertIn('Listen /run/cups/cups.sock', INSTALLER)
        self.assertIn('WebInterface No', INSTALLER)
        self.assertIn('Browsing Off', INSTALLER)
        self.assertNotIn('Listen *:631', INSTALLER)
        self.assertNotIn('Port 631', INSTALLER)
        self.assertIn('disable --now cups-browsed.service', INSTALLER)
        self.assertIn('enable cups.service', INSTALLER)
        self.assertIn('enable ipp-usb.service', INSTALLER)

    def test_ql_usb_path_and_udev_stay_in_place(self):
        self.assertIn('99-screentra-ql-printer.rules', INSTALLER)
        self.assertIn('GROUP="lp"', INSTALLER)
        self.assertIn('SupplementaryGroups=lp', INSTALLER)
        self.assertIn('KERNEL=="lp[0-9]*"', QL_UDEV)
        self.assertIn('idVendor}=="04f9"', QL_UDEV)
        self.assertIn('screentra-client-printer.service', INSTALLER)

    def test_iso_package_and_verification_lists_include_cups(self):
        for package in CUPS_PACKAGES:
            self.assertIn(package, ISO_INSTALL)
            self.assertIn(package, ISO_BUILD)
        self.assertNotIn('cups-browsed', ISO_INSTALL)
        self.assertIn('for unit in ssh NetworkManager seatd cups ipp-usb', ISO_INSTALL)

    def test_heartbeat_reports_cups_ready(self):
        args = mock.Mock(
            client_id='cups-player',
            name='cups-player',
            role='player',
            version='0.1.22',
            cache_dir='/tmp',
            active_layout_id=None,
            max_displays=1,
        )
        with mock.patch.object(heartbeat, 'detect_displays', return_value=[]), \
                mock.patch.object(heartbeat, 'read_mem', return_value=(1, 2)), \
                mock.patch.object(heartbeat, 'read_disk', return_value=(1, 2)), \
                mock.patch.object(heartbeat, 'read_uptime', return_value=10), \
                mock.patch.object(heartbeat, 'read_cpu_usage', return_value=0.1), \
                mock.patch.object(heartbeat, 'read_cpu_temp', return_value=None), \
                mock.patch.object(heartbeat, 'read_command_result', return_value=(None, None)), \
                mock.patch.object(heartbeat, '_display_governance_count', return_value=None), \
                mock.patch.object(heartbeat, '_touch_binding', return_value=None), \
                mock.patch.object(heartbeat, '_read_theme', return_value=None), \
                mock.patch.object(heartbeat, 'local_ip', return_value='127.0.0.1'), \
                mock.patch.object(heartbeat, '_cups_ready', return_value=True):
            payload = heartbeat.payload(args)
        self.assertTrue(payload['cups_ready'])
        with mock.patch.object(heartbeat.socket, 'create_connection', side_effect=OSError('closed')):
            self.assertFalse(heartbeat._cups_ready())


if __name__ == '__main__':
    unittest.main()

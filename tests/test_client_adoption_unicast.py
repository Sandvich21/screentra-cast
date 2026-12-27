#!/usr/bin/env python3
import importlib.util
import ipaddress
import json
import os
import socket
import struct
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'screentra_client_adoption_unicast',
    ROOT / 'player-client/scripts/screentra-client-adoption.py',
)
adoption = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(adoption)


def _free_udp_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def _encode_name(name):
    return adoption.encode_dns_name(name)


def _dns_response(query, answers):
    ident = query[:2]
    flags = struct.pack('!H', 0x8180)
    counts = struct.pack('!HHHH', 1, len(answers), 0, 0)
    question = query[12:]
    body = bytearray()
    for name, rtype, rdata in answers:
        body.extend(_encode_name(name))
        body.extend(struct.pack('!HHIH', rtype, adoption.DNS_CLASS_IN, 30, len(rdata)))
        body.extend(rdata)
    return ident + flags + counts + question + bytes(body)


def _ptr_rdata(target):
    return _encode_name(target)


def _srv_rdata(target, port=3000, priority=0, weight=0):
    return struct.pack('!HHH', priority, weight, port) + _encode_name(target)


def _a_rdata(address):
    return ipaddress.IPv4Address(address).packed


class _FakeDnsServer:
    def __init__(self, mapping):
        self.mapping = mapping
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(('127.0.0.1', 0))
        self.sock.settimeout(0.2)
        self.port = self.sock.getsockname()[1]
        self._stop = threading.Event()
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.queries = []

    def start(self):
        self.thread.start()
        return self

    def close(self):
        self._stop.set()
        try:
            self.sock.close()
        except OSError:
            pass
        self.thread.join(timeout=1)

    def _serve(self):
        while not self._stop.is_set():
            try:
                data, addr = self.sock.recvfrom(4096)
            except OSError:
                continue
            try:
                parsed = adoption.parse_dns_message(data)
            except ValueError:
                continue
            question = parsed['questions'][0]
            key = (question['name'], question['type'])
            self.queries.append(key)
            answers = self.mapping.get(key, [])
            try:
                self.sock.sendto(_dns_response(data, answers), addr)
            except OSError:
                return


class ClientAdoptionUnicastTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.install = Path(self.temp.name)
        (self.install / 'client-id').write_text('ripley-unicast-test\n', encoding='utf-8')
        self.addCleanup(self.temp.cleanup)
        adoption.reset_unicast_announce_cache()
        self.addCleanup(adoption.reset_unicast_announce_cache)
        self.env = mock.patch.dict(
            os.environ,
            {
                'RIPLEY_CLIENT_DIR': str(self.install),
                'RIPLEY_CLIENT_ID': 'ripley-unicast-test',
                'SCREENTRA_ETC_ANNOUNCE_TARGETS': str(self.install / 'missing-etc-targets'),
                'SCREENTRA_RESOLV_CONF': str(self.install / 'resolv.conf'),
                'SCREENTRA_DHCP_LEASE_PATHS': str(self.install / 'missing.lease'),
                'SCREENTRA_DISCOVERY_PORT': '3911',
            },
            clear=False,
        )
        self.env.start()
        self.addCleanup(self.env.stop)
        (self.install / 'resolv.conf').write_text('nameserver 127.0.0.1\n', encoding='utf-8')

    def test_parse_resolv_conf_reads_search_domain_and_nameservers(self):
        parsed = adoption.parse_resolv_conf(
            '\n'.join([
                '# generated',
                'nameserver 10.0.0.53',
                'nameserver 2001:db8::53',
                'search site.example corp.example',
                'domain ignored.example',
                'options ndots:1',
                '; comment',
                'nameserver not-an-ip',
            ])
        )
        self.assertEqual(parsed['nameservers'], ['10.0.0.53', '2001:db8::53'])
        self.assertEqual(parsed['search'], ['site.example', 'corp.example'])

        domain_only = adoption.parse_resolv_conf('domain home.arpa\nnameserver 192.168.1.1\n')
        self.assertEqual(domain_only['search'], ['home.arpa'])
        self.assertEqual(domain_only['nameservers'], ['192.168.1.1'])

        loaded = adoption.load_resolv_conf(self.install / 'resolv.conf')
        self.assertEqual(loaded['nameservers'], ['127.0.0.1'])

    def test_dns_name_and_query_wire_encoding(self):
        encoded = adoption.encode_dns_name('_screentra._tcp.home.arpa')
        self.assertEqual(
            encoded,
            b'\x0a_screentra\x04_tcp\x04home\x04arpa\x00',
        )
        query = adoption.build_dns_query('_screentra._tcp.home.arpa', adoption.DNS_TYPE_PTR, query_id=0x1234)
        self.assertEqual(query[:2], b'\x12\x34')
        parsed = adoption.parse_dns_message(query)
        self.assertEqual(parsed['id'], 0x1234)
        self.assertEqual(parsed['questions'][0]['name'], '_screentra._tcp.home.arpa')
        self.assertEqual(parsed['questions'][0]['type'], adoption.DNS_TYPE_PTR)

    def test_dns_ptr_and_srv_response_parsing_with_compression(self):
        query = adoption.build_dns_query('_screentra._tcp.site.example', adoption.DNS_TYPE_PTR, query_id=7)
        ptr_target = 'Screentra Cast._screentra._tcp.site.example'
        response = _dns_response(
            query,
            [('_screentra._tcp.site.example', adoption.DNS_TYPE_PTR, _ptr_rdata(ptr_target))],
        )
        parsed = adoption.parse_dns_message(response)
        self.assertEqual(parsed['records'][0]['target'], ptr_target.lower())

        srv_query = adoption.build_dns_query(ptr_target, adoption.DNS_TYPE_SRV, query_id=8)
        srv_response = _dns_response(
            srv_query,
            [(ptr_target, adoption.DNS_TYPE_SRV, _srv_rdata('screentra.site.example', port=3000))],
        )
        srv = adoption.parse_dns_message(srv_response)
        record = srv['records'][0]
        self.assertEqual(record['type'], adoption.DNS_TYPE_SRV)
        self.assertEqual(record['port'], 3000)
        self.assertEqual(record['target'], 'screentra.site.example')

        compressed = bytearray(srv_query)
        # Replace the question name with a pointer back to offset 12 after writing a dummy header already present.
        parsed_query = adoption.parse_dns_message(bytes(compressed))
        self.assertEqual(parsed_query['questions'][0]['name'], ptr_target.lower())

        pointer_message = (
            struct.pack('!HHHHHH', 9, 0x8180, 1, 1, 0, 0)
            + _encode_name('screentra.site.example')
            + struct.pack('!HH', adoption.DNS_TYPE_A, adoption.DNS_CLASS_IN)
            + b'\xc0\x0c'
            + struct.pack('!HHIH', adoption.DNS_TYPE_A, adoption.DNS_CLASS_IN, 30, 4)
            + _a_rdata('10.9.8.7')
        )
        pointer_parsed = adoption.parse_dns_message(pointer_message)
        self.assertEqual(pointer_parsed['records'][0]['name'], 'screentra.site.example')
        self.assertEqual(pointer_parsed['records'][0]['address'], '10.9.8.7')

    def test_dns_sd_ptr_then_srv_and_direct_srv(self):
        mapping = {
            ('_screentra._tcp.site.example', adoption.DNS_TYPE_PTR): [
                (
                    '_screentra._tcp.site.example',
                    adoption.DNS_TYPE_PTR,
                    _ptr_rdata('Cast._screentra._tcp.site.example'),
                )
            ],
            ('cast._screentra._tcp.site.example', adoption.DNS_TYPE_SRV): [
                (
                    'cast._screentra._tcp.site.example',
                    adoption.DNS_TYPE_SRV,
                    _srv_rdata('screentra.site.example'),
                )
            ],
            ('_screentra._tcp.direct.example', adoption.DNS_TYPE_SRV): [
                (
                    '_screentra._tcp.direct.example',
                    adoption.DNS_TYPE_SRV,
                    _srv_rdata('screentra-cast.direct.example'),
                )
            ],
        }
        server = _FakeDnsServer(mapping).start()
        self.addCleanup(server.close)
        with mock.patch.dict(os.environ, {'SCREENTRA_DNS_PORT': str(server.port)}):
            ptr_hosts = adoption.resolve_dns_sd_hosts('site.example', ['127.0.0.1'])
            direct_hosts = adoption.resolve_dns_sd_hosts('direct.example', ['127.0.0.1'])
        self.assertEqual(ptr_hosts, ['screentra.site.example'])
        self.assertEqual(direct_hosts, ['screentra-cast.direct.example'])
        self.assertIn(('_screentra._tcp.site.example', adoption.DNS_TYPE_PTR), server.queries)
        self.assertIn(('cast._screentra._tcp.site.example', adoption.DNS_TYPE_SRV), server.queries)
        self.assertIn(('_screentra._tcp.direct.example', adoption.DNS_TYPE_SRV), server.queries)

    def test_predictable_hostname_resolution_uses_getaddrinfo(self):
        names = adoption.predictable_hostnames(['site.example'])
        self.assertEqual(
            names,
            [
                'screentra.site.example',
                'screentra-cast.site.example',
                'screentra.home.arpa',
                'screentra-cast.home.arpa',
            ],
        )

        def fake_getaddrinfo(host, _port, type=0):
            mapping = {
                'screentra.site.example': '10.1.2.3',
                'screentra-cast.home.arpa': '10.1.2.4',
            }
            if host not in mapping:
                raise socket.gaierror('not found')
            return [(socket.AF_INET, socket.SOCK_DGRAM, 0, '', (mapping[host], 0))]

        with mock.patch.object(adoption.socket, 'getaddrinfo', side_effect=fake_getaddrinfo):
            resolved = []
            for hostname in names:
                resolved.extend(adoption.resolve_host_to_targets(hostname, 3911))
        self.assertEqual(resolved, [('10.1.2.3', 3911), ('10.1.2.4', 3911)])

    def test_announce_targets_file_parsing_ips_hosts_urls_ports_comments_dedupe_bounds(self):
        text = '\n'.join([
            '# site servers',
            '',
            '10.0.0.8',
            '10.0.0.8',
            '10.0.0.9:3911',
            'screentra.site.example',
            'screentra.site.example:3912',
            'https://screentra-cast.site.example:3000',
            'http://192.168.10.4:3000/ignored',
            '[2001:db8::10]:3911',
            '2001:db8::11',
            '  # trailing comment line',
            'not a host!!!',
            'https://user:pass@evil.example',
        ])
        parsed = adoption.parse_announce_targets_text(text, default_port=3911)
        self.assertEqual(
            parsed,
            [
                ('10.0.0.8', 3911),
                ('10.0.0.9', 3911),
                ('screentra.site.example', 3911),
                ('screentra.site.example', 3912),
                ('screentra-cast.site.example', 3911),
                ('192.168.10.4', 3911),
                ('2001:db8::10', 3911),
                ('2001:db8::11', 3911),
            ],
        )

        too_many = '\n'.join(f'10.0.1.{index}' for index in range(1, 80))
        bounded = adoption.parse_announce_targets_text(too_many, default_port=3911)
        self.assertEqual(len(bounded), adoption.MAX_ANNOUNCE_TARGET_LINES)

        etc_file = self.install / 'etc-targets'
        etc_file.write_text('10.2.2.2\nhttps://cast.example:3000\n', encoding='utf-8')
        (self.install / 'announce-targets').write_text('10.2.2.2\n10.2.2.3\n', encoding='utf-8')
        with mock.patch.dict(
            os.environ,
            {
                'SCREENTRA_ETC_ANNOUNCE_TARGETS': str(etc_file),
                'SCREENTRA_ANNOUNCE_TARGETS': '10.2.2.4, screentra.override.example',
            },
        ):
            loaded = adoption.load_preseeded_announce_targets(self.install, default_port=3911)
        self.assertEqual(
            loaded,
            [
                ('10.2.2.4', 3911),
                ('screentra.override.example', 3911),
                ('10.2.2.2', 3911),
                ('cast.example', 3911),
                ('10.2.2.3', 3911),
            ],
        )

    def test_dhcp_lease_hint_parsing_and_missing_files_are_noops(self):
        dhclient = '\n'.join([
            'lease {',
            '  interface "eth0";',
            '  fixed-address 10.0.0.50;',
            '  option screentra-server "https://screentra.site.example:3000";',
            '}',
        ])
        self.assertEqual(
            adoption.parse_dhcp_lease_hint(dhclient, default_port=3911),
            ('screentra.site.example', 3911),
        )
        networkd = 'ADDRESS=10.0.0.50\nSCREENTRA_SERVER=10.8.8.8\n'
        self.assertEqual(
            adoption.parse_dhcp_lease_hint(networkd, default_port=3911),
            ('10.8.8.8', 3911),
        )
        self.assertIsNone(adoption.parse_dhcp_lease_hint('lease { option routers 10.0.0.1; }\n'))
        self.assertIsNone(adoption.load_dhcp_announce_hint(default_port=3911))

        lease = self.install / 'nm.lease'
        lease.write_text('screentra-cast-server=cast.site.example:3911\n', encoding='utf-8')
        with mock.patch.dict(os.environ, {'SCREENTRA_DHCP_LEASE_PATHS': str(lease)}):
            self.assertEqual(
                adoption.load_dhcp_announce_hint(default_port=3911),
                ('cast.site.example', 3911),
            )

    def test_discover_dedupes_and_bounds_unicast_targets(self):
        lines = [f'10.3.0.{index}' for index in range(1, 20)]
        (self.install / 'announce-targets').write_text('\n'.join(lines) + '\n10.3.0.1\n', encoding='utf-8')
        with mock.patch.object(adoption.socket, 'getaddrinfo', side_effect=socket.gaierror('no dns')):
            targets = adoption.discover_unicast_announce_targets(self.install, default_port=3911)
        self.assertEqual(len(targets), adoption.MAX_UNICAST_TARGETS)
        self.assertEqual(len(set(targets)), len(targets))
        self.assertEqual(targets[0], ('10.3.0.1', 3911))
        self.assertTrue(all(port == 3911 for _ip, port in targets))

    def test_periodic_refresh_reuses_cache_until_interval(self):
        calls = {'count': 0}

        def fake_discover(install_dir=None, default_port=None, now=None):
            calls['count'] += 1
            return [('10.4.4.4', 3911)]

        with mock.patch.object(adoption, 'discover_unicast_announce_targets', side_effect=fake_discover):
            first = adoption.refresh_unicast_announce_targets(self.install, now=100.0, force=True)
            second = adoption.refresh_unicast_announce_targets(self.install, now=130.0, force=False)
            third = adoption.refresh_unicast_announce_targets(self.install, now=161.0, force=False)
        self.assertEqual(first, [('10.4.4.4', 3911)])
        self.assertEqual(second, first)
        self.assertEqual(third, first)
        self.assertEqual(calls['count'], 2)

    def test_unicast_and_broadcast_announce_sending(self):
        announce_port = _free_udp_port()
        unicast_port = _free_udp_port()
        broadcast = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        broadcast.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        broadcast.bind(('127.0.0.1', announce_port))
        broadcast.settimeout(2.0)
        unicast = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        unicast.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        unicast.bind(('127.0.0.1', unicast_port))
        unicast.settimeout(2.0)
        self.addCleanup(broadcast.close)
        self.addCleanup(unicast.close)

        (self.install / 'announce-targets').write_text(f'127.0.0.1:{unicast_port}\n', encoding='utf-8')
        with mock.patch.dict(
            os.environ,
            {
                'SCREENTRA_DISCOVERY_PORT': str(announce_port),
                'SCREENTRA_ANNOUNCE_TARGET': '127.0.0.1',
            },
        ), mock.patch.object(adoption.socket, 'getaddrinfo', side_effect=lambda host, *args, **kwargs: (
            [(socket.AF_INET, socket.SOCK_DGRAM, 0, '', ('127.0.0.1', 0))]
            if host == '127.0.0.1' or adoption._parse_ip(host)
            else (_ for _ in ()).throw(socket.gaierror('skip'))
        )):
            # Preseeded IP targets resolve without DNS.
            adoption.refresh_unicast_announce_targets(self.install, force=True)
            payload = adoption.send_announcement(self.install)

        self.assertEqual(payload['protocol'], 'SCREENTRA_CLIENT_ANNOUNCE_V1')
        primary, _addr = broadcast.recvfrom(4096)
        extra, _addr = unicast.recvfrom(4096)
        primary_payload = json.loads(primary.decode('utf-8'))
        extra_payload = json.loads(extra.decode('utf-8'))
        self.assertEqual(primary_payload['protocol'], 'SCREENTRA_CLIENT_ANNOUNCE_V1')
        self.assertEqual(extra_payload['protocol'], 'SCREENTRA_CLIENT_ANNOUNCE_V1')
        self.assertEqual(primary_payload['client_id'], 'ripley-unicast-test')
        self.assertNotIn('code', primary_payload)
        self.assertEqual(set(primary_payload), set(extra_payload))

        source = (ROOT / 'player-client/scripts/screentra-client-adoption.py').read_text(encoding='utf-8')
        self.assertIn('255.255.255.255', source)
        self.assertNotIn('https://', source.split('def send_announcement', 1)[1][:800])
        self.assertNotIn('/api/adopt', source)

    def test_existing_broadcast_target_still_used_when_no_unicast_hints(self):
        announce_port = _free_udp_port()
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(('127.0.0.1', announce_port))
        sock.settimeout(2.0)
        self.addCleanup(sock.close)
        with mock.patch.dict(
            os.environ,
            {
                'SCREENTRA_DISCOVERY_PORT': str(announce_port),
                'SCREENTRA_ANNOUNCE_TARGET': '127.0.0.1',
            },
        ), mock.patch.object(adoption.socket, 'getaddrinfo', side_effect=socket.gaierror('none')):
            adoption.refresh_unicast_announce_targets(self.install, force=True)
            self.assertEqual(adoption.cached_unicast_announce_targets(), [])
            adoption.send_announcement(self.install)
        data, _addr = sock.recvfrom(4096)
        payload = json.loads(data.decode('utf-8'))
        self.assertEqual(payload['protocol'], 'SCREENTRA_CLIENT_ANNOUNCE_V1')


if __name__ == '__main__':
    unittest.main()

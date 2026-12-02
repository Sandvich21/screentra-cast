#!/usr/bin/env python3
"""Characterization (golden) tests for the player-side RTSP/camera proxy.

Pins the ffmpeg argv built by the cached player renderer and the stream-URL
validation, so extracting the camera into an add-on cannot change them.
Set GOLDEN_UPDATE=1 to rewrite tests/golden/camera_player_argv.json.
"""
import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / 'player-client/scripts/screentra-player-renderer.py'
GOLDEN = ROOT / 'tests/golden/camera_player_argv.json'
spec = importlib.util.spec_from_file_location('screentra_player_renderer_camera_golden', MODULE_PATH)
renderer = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(renderer)

URL = 'rtsp://cam.example/stream1'
CLEAN_ENV = {
    'SCREENTRA_FFMPEG_BIN': '/usr/bin/ffmpeg',
    'RIPLEY_DISPLAY_INDEX': '0',
}


def argv(props, env=None):
    merged = dict(CLEAN_ENV)
    merged.update(env or {})
    with mock.patch.dict(os.environ, merged, clear=True):
        return renderer._camera_stream_command(URL, props)


def url_for(widgets, widget_id='cam', raw_layout=None):
    with tempfile.TemporaryDirectory() as temp:
        cache = Path(temp)
        text = raw_layout if raw_layout is not None else json.dumps({'widgets': widgets})
        (cache / 'assigned-layout.json').write_text(text, encoding='utf-8')
        with mock.patch.dict(os.environ, CLEAN_ENV, clear=True):
            return renderer._camera_stream_url(cache, widget_id)


class CameraPlayerGoldenTests(unittest.TestCase):
    def test_argv_and_url_validation_match_golden(self):
        actual = {
            'defaults': argv({}),
            'props_none': argv(None),
            'fps_clamped_low': argv({'output_fps': 0, 'output_width': 10}),
            'fps_clamped_high': argv({'output_fps': 500, 'output_width': 99999}),
            'invalid_numbers': argv({'output_fps': 'x', 'output_width': 'y'}),
            'interpolated': argv({'output_fps': 10, 'output_width': 640, 'frame_interpolation': True}),
            'interpolation_requires_literal_true': argv({'output_fps': 10, 'frame_interpolation': 'true'}),
            'interpolation_needs_fps_over_one': argv({'output_fps': 1, 'frame_interpolation': True}),
            'env_caps': argv({'output_fps': 25, 'output_width': 1600},
                             {'SCREENTRA_CAMERA_MAX_FPS': '12', 'SCREENTRA_CAMERA_MAX_WIDTH': '800'}),
            'vaapi': argv({'output_fps': 8, 'output_width': 800},
                          {'SCREENTRA_FFMPEG_HWACCEL': 'vaapi', 'SCREENTRA_VAAPI_DEVICE': '/dev/dri/renderD128'}),
            'vaapi_interpolated': argv({'output_fps': 8, 'frame_interpolation': True},
                                       {'SCREENTRA_FFMPEG_HWACCEL': 'vaapi'}),
            'vaapi_rejects_non_dri_device': argv({}, {'SCREENTRA_FFMPEG_HWACCEL': 'vaapi', 'SCREENTRA_VAAPI_DEVICE': '/tmp/x'}),
            'stream_url': {
                'rtsp_ok': url_for([{'id': 'cam', 'props': {'stream_url': 'rtsp://u:p@10.0.0.5:554/s'}}]),
                'rtsps_ok': url_for([{'id': 'cam', 'props': {'stream_url': 'RTSPS://host/s'}}]),
                'http_rejected': url_for([{'id': 'cam', 'props': {'stream_url': 'http://host/s'}}]),
                'no_host_rejected': url_for([{'id': 'cam', 'props': {'stream_url': 'rtsp:///s'}}]),
                'bad_port_rejected': url_for([{'id': 'cam', 'props': {'stream_url': 'rtsp://host:99999999/s'}}]),
                'newline_rejected': url_for([{'id': 'cam', 'props': {'stream_url': 'rtsp://host/s\nx'}}]),
                'too_long_rejected': url_for([{'id': 'cam', 'props': {'stream_url': 'rtsp://host/' + 'a' * 5000}}]),
                'unknown_widget': url_for([{'id': 'cam', 'props': {'stream_url': 'rtsp://host/s'}}], widget_id='other'),
                'oversized_widget_id': url_for([], widget_id='x' * 129),
                'malformed_layout': url_for([], raw_layout='not json'),
            },
        }
        if os.environ.get('GOLDEN_UPDATE'):
            GOLDEN.write_text(json.dumps(actual, indent=2, sort_keys=True) + '\n', encoding='utf-8')
            return
        expected = json.loads(GOLDEN.read_text(encoding='utf-8'))
        self.assertEqual(expected, json.loads(json.dumps(actual)))


if __name__ == '__main__':
    unittest.main()

//! Phase 5 unit tests: camera definitions, host-built argv, credential handling, grants, MJPEG splitting, legacy
//! URL migration.  Hostile inputs throughout; no network.
use super::super::camera::*;

fn def() -> CameraDef {
    CameraDef { scheme: "rtsp".into(), host: "cam.lan".into(), port: 554, path: "/stream1".into(), fps: 5, width: 960, transport: "tcp".into(), clients: vec!["c1".into()] }
}

#[test]
fn hostile_definitions_are_rejected() {
    let bad: Vec<Box<dyn Fn(&mut CameraDef)>> = vec![
        Box::new(|d| d.scheme = "http".into()),
        Box::new(|d| d.scheme = "rtspu".into()),
        Box::new(|d| d.host = "user:pw@cam".into()),
        Box::new(|d| d.host = "cam lan".into()),
        Box::new(|d| d.host = "-oProxyCommand=x".into()),
        Box::new(|d| d.host = "".into()),
        Box::new(|d| d.host = "cam/../x".into()),
        Box::new(|d| d.port = 0),
        Box::new(|d| d.path = "stream".into()),
        Box::new(|d| d.path = "/a b".into()),
        Box::new(|d| d.path = "/a\n-i".into()),
        Box::new(|d| d.path = "/a#frag".into()),
        Box::new(|d| d.path = "/@evil".into()),
        Box::new(|d| d.path = format!("/{}", "a".repeat(2000))),
        Box::new(|d| d.fps = 0),
        Box::new(|d| d.fps = 31),
        Box::new(|d| d.width = 319),
        Box::new(|d| d.width = 961),
        Box::new(|d| d.width = 4000),
        Box::new(|d| d.clients = vec!["a b".into()]),
        Box::new(|d| d.transport = "sctp".into()),
    ];
    for (i, f) in bad.iter().enumerate() {
        let mut d = def();
        f(&mut d);
        assert!(d.validate().is_err(), "case {i} must be rejected: {d:?}");
    }
    def().validate().unwrap();
    for id in ["", "A", "-x", "a_b", "a/b", &"a".repeat(41)] {
        assert!(validate_camera_id(id).is_err(), "{id}");
    }
    assert!(serde_json::from_value::<CameraDef>(serde_json::json!({"host":"cam","url":"rtsp://x"})).is_err(), "no free-form fields");
}

#[test]
fn argv_is_host_built_tcp_only_and_points_at_the_relay() {
    let a = ffmpeg_argv(&def(), Some("admin:p@ss:w/rd"));
    assert_eq!(a[0], FFMPEG);
    let i = a.iter().position(|x| x == "-rtsp_transport").unwrap();
    assert_eq!(a[i + 1], "tcp");
    let url = &a[a.iter().position(|x| x == "-i").unwrap() + 1];
    assert_eq!(url, "rtsp://admin:p%40ss%3Aw%2Frd@127.0.0.1:20000/stream1", "credential is percent-encoded; host is the relay");
    assert!(!a.iter().any(|x| x.contains("cam.lan")), "the camera host is only a network target");
    assert!(a.contains(&"-an".to_string()) && a.last().unwrap() == "pipe:1");
    assert!(a.iter().any(|x| x == "fps=5,scale=960:-2"));
    let none = ffmpeg_argv(&def(), None);
    assert!(none.iter().any(|x| x == "rtsp://127.0.0.1:20000/stream1"));
    let t = def().target("front");
    assert_eq!((t.host.as_str(), t.port, t.component.as_str()), ("cam.lan", 554, "relay@front"));
    let mut udp = def();
    udp.transport = "udp".into();
    let direct = ffmpeg_argv_direct(&udp, Some("admin:secret"));
    assert!(direct.windows(2).any(|w| w[0] == "-rtsp_transport" && w[1] == "udp"));
    let url = &direct[direct.iter().position(|x| x == "-i").unwrap() + 1];
    assert_eq!(url, "rtsp://admin:secret@cam.lan:554/stream1");
    assert!(direct.iter().any(|x| x == "nobuffer"));
}

#[test]
fn credentials_are_validated() {
    assert!(validate_credential("").is_err());
    assert!(validate_credential("a\nb").is_err());
    assert!(validate_credential(&"x".repeat(513)).is_err());
    validate_credential("user:pass").unwrap();
}

#[test]
fn mjpeg_splitter_handles_split_and_garbage() {
    let f1 = [vec![0xFF, 0xD8], vec![1, 2, 0xFF, 0x00, 3], vec![0xFF, 0xD9]].concat();
    let f2 = [vec![0xFF, 0xD8, 9, 9], vec![0xFF, 0xD9]].concat();
    let stream = [vec![7, 7, 0xFF], f1.clone(), f2.clone(), vec![0xFF, 0xD8, 5]].concat();
    for chunk in [1usize, 2, 3, 7, 1000] {
        let mut s = MjpegSplitter::default();
        let mut got = vec![];
        for c in stream.chunks(chunk) {
            got.extend(s.push(c));
        }
        assert_eq!(got, vec![f1.clone(), f2.clone()], "chunk {chunk}");
    }
    let mut s = MjpegSplitter::default();
    let mut big = vec![0xFF, 0xD8];
    big.resize(MAX_FRAME_BYTES + 10, 0);
    assert!(s.push(&big).is_empty());
    assert_eq!(s.push(&[0xFF, 0xD8, 1, 0xFF, 0xD9]).len(), 1, "an oversized frame is dropped, the next one works");
}

#[test]
fn registry_never_reveals_credentials_and_grants_are_per_client() {
    let dir = std::env::temp_dir().join(format!("cam-reg-{}-{}", std::process::id(), line!()));
    let _ = std::fs::remove_dir_all(&dir);
    let r = CameraRegistry::open(&dir);
    r.put("front", def(), Some("admin:TOPSECRET-test")).unwrap();
    let listed = r.list().to_string();
    assert!(!listed.contains("TOPSECRET"), "{listed}");
    assert!(listed.contains("\"has_credential\":true"));
    assert!(!std::fs::read_to_string(dir.join("addon-camera/cameras.json")).unwrap().contains("TOPSECRET"));
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(dir.join("addon-secrets/screentra.camera/camera.front")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(r.credential("front").as_deref(), Some("admin:TOPSECRET-test"));
    assert!(r.can_view("front", Some("c1"), false));
    assert!(!r.can_view("front", Some("c2"), false));
    assert!(!r.can_view("front", None, false));
    assert!(r.can_view("front", None, true));
    assert!(!r.can_view("other", None, true));
    // keep / clear
    r.put("front", def(), None).unwrap();
    assert!(r.credential("front").is_some());
    r.put("front", def(), Some("")).unwrap();
    assert!(r.credential("front").is_none());
    assert!(r.put("../x", def(), None).is_err());
    assert!(r.put("x", def(), Some("a\u{0}b")).is_err());
    // persisted
    let r2 = CameraRegistry::open(&dir);
    assert_eq!(r2.get("front"), Some(def()));
    assert!(r2.delete("front").unwrap());
    assert!(r2.get("front").is_none());
    // a symlinked secret is not followed
    r2.put("sym", def(), Some("u:p")).unwrap();
    let p = dir.join("addon-secrets/screentra.camera/camera.sym");
    std::fs::remove_file(&p).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", &p).unwrap();
    assert!(r2.credential("sym").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_urls_migrate_into_definition_and_credential() {
    let (d, c) = parse_legacy_url("rtsp://admin:p%40ss@192.168.1.20:8554/Streaming/Channels/101").unwrap();
    assert_eq!((d.host.as_str(), d.port, d.path.as_str(), d.scheme.as_str()), ("192.168.1.20", 8554, "/Streaming/Channels/101", "rtsp"));
    assert_eq!(c.as_deref(), Some("admin:p@ss"));
    let (d, c) = parse_legacy_url("RTSPS://cam.lan/live").unwrap();
    assert_eq!((d.scheme.as_str(), d.port, c), ("rtsps", 322, None));
    let (d, _) = parse_legacy_url("rtsp://[fd00::5]:554/x").unwrap();
    assert_eq!(d.host, "fd00::5");
    for bad in ["http://cam/x", "rtsp://cam:99999/x", "rtsp://cam/a b", "rtsp://ca m/x", "rtsp:///x"] {
        assert!(parse_legacy_url(bad).is_err(), "{bad}");
    }
}

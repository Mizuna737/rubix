use super::*;
use rubix_device_kit::{ControlOption, DeviceInfo};
use serde_json::json;

fn control(kind: ControlKind, value: Json) -> Control {
    Control { control: "c".into(), label: "C".into(), group: "g".into(), kind, value, writable: true }
}

fn choice(value: &str) -> Control {
    let options = ["a", "b", "c"].iter().map(|id| ControlOption { id: (*id).into(), label: (*id).into() }).collect();
    control(ControlKind::Choice { options }, json!(value))
}

fn range(value: f64) -> Control {
    control(ControlKind::Range { min: 0.0, max: 10.0, step: 4.0, unit: String::new() }, json!(value))
}

fn kw(s: &str) -> Json {
    json!(s)
}

#[test]
fn toggle_flips_and_takes_literals() {
    let t = control(ControlKind::Toggle, json!(false));
    assert_eq!(resolve(&t, &kw("Toggle")), Some(Op::Set(json!(true))));
    let on = control(ControlKind::Toggle, json!(true));
    assert_eq!(resolve(&on, &kw("Toggle")), Some(Op::Set(json!(false))));
    assert_eq!(resolve(&on, &json!(true)), Some(Op::Set(json!(true))));
    assert_eq!(resolve(&on, &json!("yes")), None);
    assert_eq!(resolve(&on, &kw("Next")), None);
    assert_eq!(resolve(&on, &kw("Invoke")), None);
}

#[test]
fn choice_cycles_and_wraps() {
    assert_eq!(resolve(&choice("a"), &kw("Next")), Some(Op::Set(json!("b"))));
    assert_eq!(resolve(&choice("c"), &kw("Next")), Some(Op::Set(json!("a"))));
    assert_eq!(resolve(&choice("a"), &kw("Prev")), Some(Op::Set(json!("c"))));
    assert_eq!(resolve(&choice("zzz"), &kw("Next")), Some(Op::Set(json!("a"))));
    assert_eq!(resolve(&choice("zzz"), &kw("Prev")), Some(Op::Set(json!("c"))));
    assert_eq!(resolve(&choice("a"), &json!("b")), Some(Op::Set(json!("b"))));
    assert_eq!(resolve(&choice("a"), &json!("nope")), None);
    assert_eq!(resolve(&choice("a"), &kw("Toggle")), None);
    let empty = control(ControlKind::Choice { options: vec![] }, Json::Null);
    assert_eq!(resolve(&empty, &kw("Next")), None);
}

#[test]
fn range_steps_and_clamps() {
    assert_eq!(resolve(&range(2.0), &kw("Next")), Some(Op::Set(json!(6))));
    assert_eq!(resolve(&range(8.0), &kw("Next")), Some(Op::Set(json!(10))));
    assert_eq!(resolve(&range(1.0), &kw("Prev")), Some(Op::Set(json!(0))));
    assert_eq!(resolve(&range(5.0), &json!(7)), Some(Op::Set(json!(7))));
    assert_eq!(resolve(&range(5.0), &json!("7")), None);
    assert_eq!(resolve(&range(5.0), &kw("Toggle")), None);
    let half = control(ControlKind::Range { min: 0.0, max: 1.0, step: 0.25, unit: String::new() }, json!(0.5));
    assert_eq!(resolve(&half, &kw("Next")), Some(Op::Set(json!(0.75))));
}

#[test]
fn trigger_only_invokes() {
    let t = control(ControlKind::Trigger, Json::Null);
    assert_eq!(resolve(&t, &kw("Invoke")), Some(Op::Invoke));
    assert_eq!(resolve(&t, &kw("Toggle")), None);
    assert_eq!(resolve(&t, &json!(1)), None);
}

#[test]
fn color_and_per_key_kinds_take_literals_only() {
    let c = control(ControlKind::Color, json!("#000000"));
    assert_eq!(resolve(&c, &json!("#ff0000")), Some(Op::Set(json!("#ff0000"))));
    assert_eq!(resolve(&c, &json!(3)), None);
    let k = control(ControlKind::KeyColors { keys: vec!["1".into()] }, json!({}));
    assert_eq!(resolve(&k, &json!({"1": "#fff"})), Some(Op::Set(json!({"1": "#fff"}))));
    assert_eq!(resolve(&k, &kw("Next")), None);
    assert_eq!(resolve(&k, &json!("#fff")), None);
}

#[test]
fn read_only_controls_are_inapplicable() {
    let mut t = control(ControlKind::Toggle, json!(false));
    t.writable = false;
    assert_eq!(resolve(&t, &kw("Toggle")), None);
}

#[test]
fn load_time_checks() {
    assert!(value_problem("d", "c", &kw("Toggle")).is_none());
    assert!(value_problem("d", "c", &json!(5)).is_none());
    assert!(value_problem("d", "c", &kw("toggle")).is_some());
    assert!(value_problem("d", "c", &kw("NEXT")).is_some());
    assert!(value_problem("d", "c", &kw("#ff0000")).is_none());
    assert!(value_problem("", "c", &json!(1)).is_some());
    assert!(value_problem("d", "c", &Json::Null).is_some());
}

#[test]
fn typed_values() {
    assert_eq!(parse_value_text("true"), json!(true));
    assert_eq!(parse_value_text(" 50 "), json!(50));
    assert_eq!(parse_value_text("0.5"), json!(0.5));
    assert_eq!(parse_value_text("Toggle"), json!("Toggle"));
    assert_eq!(parse_value_text("#ff0000"), json!("#ff0000"));
    assert_eq!(parse_value_text(r##"{"1":"#fff"}"##), json!({"1": "#fff"}));
}

fn descriptor(device: &str, controls: Vec<Control>) -> DeviceDescriptor {
    DeviceDescriptor { info: DeviceInfo { device: device.into(), label: device.into(), usb: None, profile: None }, controls }
}

fn up(addon: &str, generation: u64, devices: Vec<DeviceDescriptor>) -> (Update, mpsc::Receiver<Command>) {
    let (commands, rx) = mpsc::channel();
    (Update::Up { addon: addon.into(), generation, devices, commands }, rx)
}

#[test]
fn cache_follows_events_and_generations() {
    let mut cache = DeviceControls::default();
    assert!(!cache.applies("d", "c", &kw("Toggle")), "absent addon is inapplicable");
    let mut t = control(ControlKind::Toggle, json!(false));
    t.control = "mode".into();
    let (u, rx) = up("addon", 2, vec![descriptor("d", vec![t.clone()])]);
    cache.apply(u);
    assert!(cache.applies("d", "mode", &kw("Toggle")));
    assert!(!cache.applies("d", "nope", &kw("Toggle")));
    assert!(!cache.applies("other", "mode", &kw("Toggle")));

    assert!(cache.run("d", "mode", &kw("Toggle")));
    let cmd = rx.try_recv().unwrap();
    assert_eq!(cmd.op, Op::Set(json!(true)));
    assert!(cache.run("d", "mode", &kw("Toggle")), "second press steps from the optimistic value");
    assert_eq!(rx.try_recv().unwrap().op, Op::Set(json!(false)));

    let ev = |event| Update::Event { addon: "addon".into(), generation: 2, event };
    cache.apply(ev(Message::ValueChanged { device: "d".into(), control: "mode".into(), value: json!(true) }));
    assert_eq!(cache.all_devices()[0].controls[0].value, json!(true));
    cache.apply(Update::Event { addon: "addon".into(), generation: 1, event: Message::DeviceRemoved { device: "d".into() } });
    assert_eq!(cache.all_devices().len(), 1, "an old connection's event is ignored");
    cache.apply(ev(Message::DeviceRemoved { device: "d".into() }));
    assert!(cache.all_devices().is_empty());

    cache.apply(Update::Down { addon: "addon".into(), generation: 1 });
    assert_eq!(cache.snapshot().len(), 1, "a stale Down is ignored");
    cache.apply(Update::Down { addon: "addon".into(), generation: 2 });
    assert!(cache.snapshot().is_empty());
}

#[test]
fn closed_command_channel_is_not_a_send() {
    let mut cache = DeviceControls::default();
    let mut t = control(ControlKind::Toggle, json!(false));
    t.control = "mode".into();
    let (u, rx) = up("addon", 1, vec![descriptor("d", vec![t])]);
    cache.apply(u);
    drop(rx);
    assert!(!cache.run("d", "mode", &kw("Toggle")));
}

struct Dev {
    value: std::sync::Mutex<Json>,
}

impl rubix_device_kit::Device for Dev {
    fn info(&self) -> DeviceInfo {
        DeviceInfo { device: "dev".into(), label: "Dev".into(), usb: None, profile: None }
    }
    fn controls(&self) -> Vec<Control> {
        let mut c = control(ControlKind::Toggle, self.value.lock().unwrap().clone());
        c.control = "mode".into();
        vec![c]
    }
    fn set(&self, _control: &str, value: Json, _persist: bool) -> Result<(), rubix_device_kit::DeviceError> {
        *self.value.lock().unwrap() = value;
        Ok(())
    }
}

#[test]
fn talks_to_an_addon_that_starts_after_the_manager() {
    let dir = tempfile_dir();
    let (tx, rx) = mpsc::channel::<Update>();
    let tx = std::sync::Mutex::new(tx);
    // The manager starts before the addon exists.
    spawn_manager(dir.clone(), Arc::new(move |u| tx.lock().unwrap().send(u).is_ok()));

    let server = rubix_device_kit::Server::bind_in(&dir, "testAddon", "0").unwrap();
    server.add_device(Arc::new(Dev { value: std::sync::Mutex::new(json!(false)) }));
    server.serve_background().unwrap();

    let mut cache = DeviceControls::default();
    let wait = |cache: &mut DeviceControls, done: &dyn Fn(&DeviceControls) -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while !done(cache) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            cache.apply(rx.recv_timeout(left).expect("timed out waiting for an update"));
        }
    };
    wait(&mut cache, &|c| c.applies("dev", "mode", &kw("Toggle")));
    assert!(cache.run("dev", "mode", &kw("Toggle")));
    // The addon's own value_changed confirms the optimistic value.
    let confirmed = |c: &DeviceControls| c.all_devices().first().is_some_and(|d| d.controls[0].value == json!(true));
    wait(&mut cache, &confirmed);

    server.remove_socket();
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

fn tempfile_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rubixDeviceControl{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

use super::*;

fn node(node: &str, product: u16, name: &str, group: u64) -> NodeInfo {
    NodeInfo { node: node.into(), vendor: 0x1532, product, name: name.into(), group, keyboard: true, pointer: false, typing_keys: true, virtual_node: false }
}

#[test]
fn nodes_of_one_device_group_into_one_logical_device() {
    let mut reg = DeviceRegistry::default();
    let a = reg.add_node(node("event7", 0x244, "Razer Razer Tartarus Pro", 1));
    let b = reg.add_node(node("event8", 0x244, "Razer Razer Tartarus Pro Keyboard", 1));
    let c = reg.add_node(node("event9", 0x244, "Razer Razer Tartarus Pro", 1));
    assert!(a.new_device && !b.new_device && !c.new_device);
    assert_eq!(a.device, b.device);
    assert_eq!(reg.all().len(), 1);
    assert_eq!(reg.all()[0].nodes.len(), 3);
    assert_eq!(reg.all()[0].name, "Razer Razer Tartarus Pro");
}

#[test]
fn same_ids_in_different_groups_stay_separate_devices() {
    let mut reg = DeviceRegistry::default();
    reg.add_node(node("event1", 0x244, "Pad", 1));
    reg.add_node(node("event2", 0x244, "Pad", 2));
    assert_eq!(reg.all().len(), 2);
}

#[test]
fn removal_keeps_the_device_until_its_last_node_goes() {
    let mut reg = DeviceRegistry::default();
    reg.add_node(node("event7", 0x244, "Pad", 1));
    reg.add_node(node("event8", 0x244, "Pad Keyboard", 1));
    let first = reg.remove_node("event7").unwrap();
    assert!(!first.device_gone);
    assert_eq!(reg.all()[0].name, "Pad Keyboard");
    assert!(reg.for_node("event8").is_some());
    assert!(reg.remove_node("event8").unwrap().device_gone);
    assert!(reg.all().is_empty());
    assert!(reg.remove_node("event8").is_none());
}

#[test]
fn a_node_added_twice_is_not_double_counted_and_replug_gets_a_fresh_id() {
    let mut reg = DeviceRegistry::default();
    let a = reg.add_node(node("event7", 0x244, "Pad", 1));
    reg.add_node(node("event7", 0x244, "Pad", 1));
    assert_eq!(reg.all()[0].nodes.len(), 1);
    reg.remove_node("event7");
    let b = reg.add_node(node("event7", 0x244, "Pad", 9));
    assert_ne!(a.device, b.device);
}

fn virtual_node(sysname: &str, product: u16, name: &str, group: u64) -> NodeInfo {
    NodeInfo { virtual_node: true, ..node(sysname, product, name, group) }
}

#[test]
fn a_virtual_twin_joins_the_physical_device_with_the_same_ids() {
    let mut reg = DeviceRegistry::default();
    reg.add_node(node("event7", 0x244, "Razer Razer Tartarus Pro", 1));
    let twin = reg.add_node(virtual_node("event20", 0x244, "Razer Tartarus Pro (analog)", 77));
    assert!(!twin.new_device);
    assert_eq!(reg.all().len(), 1);
    assert_eq!(reg.for_node("event20").unwrap().id, reg.for_node("event7").unwrap().id);
}

#[test]
fn a_physical_node_adopts_a_virtual_device_that_came_first() {
    let mut reg = DeviceRegistry::default();
    let twin = reg.add_node(virtual_node("event20", 0x244, "Razer Tartarus Pro (analog)", 77));
    assert!(!reg.all()[0].physical);
    let pad = reg.add_node(node("event7", 0x244, "Razer Razer Tartarus Pro", 1));
    assert!(pad.became_physical && !pad.new_device);
    assert_eq!(pad.device, twin.device);
    assert_eq!(reg.all().len(), 1);
    assert!(reg.all()[0].physical);
    assert_eq!(reg.all()[0].group, 1);
    let second = reg.add_node(node("event9", 0x244, "Razer Razer Tartarus Pro", 1));
    assert!(!second.new_device && !second.became_physical);
}

#[test]
fn a_virtual_device_with_no_physical_match_stays_alone_and_irrelevant() {
    let mut reg = DeviceRegistry::default();
    reg.add_node(virtual_node("event20", 0x1, "keyd virtual keyboard", 5));
    reg.add_node(node("event7", 0x244, "Pad", 1));
    assert_eq!(reg.all().len(), 2);
    assert!(!DeviceView::from(&reg.all()[0]).relevant);
}

#[test]
fn relevance_needs_a_physical_device_with_a_profile_typing_keys_or_a_pointer() {
    assert!(is_relevant(true, true, false, false));
    assert!(is_relevant(true, false, true, false));
    assert!(is_relevant(true, false, false, true));
    assert!(!is_relevant(true, false, false, false));
    assert!(!is_relevant(false, true, true, true));
    assert!(has_typing_keys(|k| k == 30));
    assert!(!has_typing_keys(|k| matches!(k, 113..=116 | 164)));
}

#[test]
fn every_interface_of_one_usb_device_shares_a_directory() {
    use std::path::Path;
    let a = Path::new("/sys/devices/pci0000:00/0000:02:00.0/usb1/1-6/1-6:1.0/0003:1532:0244.0005/input/input9/event8");
    let b = Path::new("/sys/devices/pci0000:00/0000:02:00.0/usb1/1-6/1-6:1.2/0003:1532:0244.0007/input/input12/event11");
    assert_eq!(usb_device_dir(a), usb_device_dir(b));
    assert!(usb_device_dir(a).is_some());
    assert!(usb_device_dir(Path::new("/sys/devices/virtual/input/input49/event266")).is_none());
}

#[test]
fn rel_bitmap_words_read_most_significant_first() {
    assert!(rel_bit("143", 8) && rel_bit("143", 6) && !rel_bit("143", 11));
    assert!(rel_bit("1 0000000000000000", 64) && !rel_bit("1 0000000000000000", 0));
    assert!(!rel_bit("", 0) && !rel_bit("143", 64));
}

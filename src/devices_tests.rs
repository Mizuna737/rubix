use super::*;

fn node(node: &str, product: u16, name: &str, group: u64) -> NodeInfo {
    NodeInfo { node: node.into(), vendor: 0x1532, product, name: name.into(), group, keyboard: true, pointer: false }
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

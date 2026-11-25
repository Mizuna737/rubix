use super::*;

const ROUTE: &str = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
docker0\t00000000\t010011AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
tailscale0\t00000000\t00000000\t0001\t0\t0\t50\t00000000\t0\t0\t0\n\
enp42s0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
wlan0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
enp42s0\t0000A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";

#[test]
fn default_route_skips_builtin_noise_and_takes_lowest_metric() {
    assert_eq!(default_route_interface(ROUTE, &[]).as_deref(), Some("tailscale0"));
    assert_eq!(default_route_interface(ROUTE, &["tailscale*".to_owned()]).as_deref(), Some("enp42s0"));
    assert_eq!(default_route_interface(ROUTE, &["tailscale*".to_owned(), "enp*".to_owned()]).as_deref(), Some("wlan0"));
}

#[test]
fn default_route_ignores_down_routes_and_non_default_destinations() {
    let text = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
eth0\t00000000\t0100A8C0\t0002\t0\t0\t10\t00000000\n\
eth1\t0000A8C0\t00000000\t0001\t0\t0\t10\t00FFFFFF\n";
    assert_eq!(default_route_interface(text, &[]), None);
}

#[test]
fn rate_is_a_delta_over_time_and_zero_after_a_counter_reset() {
    assert_eq!(rate_between(1000, 3000, 2.0), 1000.0);
    assert_eq!(rate_between(5000, 100, 2.0), 0.0);
    assert_eq!(rate_between(100, 100, 0.0), 0.0);
}

#[test]
fn rates_format_with_a_short_unit() {
    assert_eq!(format_rate(0.0), "0B");
    assert_eq!(format_rate(40.0 * 1024.0), "40K");
    assert_eq!(format_rate(1.2 * 1024.0 * 1024.0), "1.2M");
}

//! Counter fixtures run on every platform. The Linux process test reads actual procfs.
use dn7_agent::metrics::{Error, Filesystem, Sample};
use std::time::{Duration, Instant};

const CPU: &[u8] = b"cpu  10 2 3 5 0 0 0 0 4 1\n";
const MEMORY: &[u8]=b"MemTotal:        8388608 kB\nMemFree:          2048000 kB\nMemAvailable:     4096000 kB\nBuffers:  42 kB\n";
const HEADER: &str = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n";

fn net(entries: &[(&str, u64, u64)]) -> Vec<u8> {
    let mut input = HEADER.to_owned();
    for (name, rx, tx) in entries {
        input.push_str(&format!(
            "  {name}: {rx} 0 0 0 0 0 0 0  {tx} 0 0 0 0 0 0 0\n"
        ));
    }
    input.into_bytes()
}
fn root() -> Filesystem {
    Filesystem::from_blocks(4096, 1000, 300, 270).unwrap()
}
fn sample(at: Instant, cpu: &[u8], links: &[(&str, u64, u64)]) -> Sample {
    Sample::from_proc(at, cpu, MEMORY, &net(links), root()).unwrap()
}

#[test]
fn use_deltas_and_available_memory_without_counting_loopback_or_guest_ticks_twice() {
    let t = Instant::now();
    let a = sample(
        t,
        CPU,
        &[("lo", 900, 800), ("eth0", 500, 100), ("br0", 10, 10)],
    );
    let b = sample(
        t + Duration::from_millis(1250),
        b"cpu 14 2 5 7 2 0 0 0 5 2\n",
        &[("br0", 20, 20), ("lo", 1900, 1800), ("eth0", 600, 300)],
    );
    let report = b.since(&a).unwrap();
    // Busy ticks 6. Idle and iowait each increased by 2.
    assert_eq!(report.cpu_busy_bp.unwrap().get(), 6000);
    assert_eq!(report.elapsed_ms.get(), 1250);
    assert_eq!(report.memory.total_bytes.get(), 8_589_934_592);
    assert_eq!(report.memory.available_bytes.get(), 4_194_304_000);
    assert_eq!(report.root_filesystem.total_bytes.get(), 4_096_000);
    assert_eq!(report.root_filesystem.used_bytes.get(), 2_867_200);
    assert_eq!(report.root_filesystem.available_bytes.get(), 1_105_920);
    assert_eq!(report.network.received_bytes.get(), 620);
    assert_eq!(report.network.sent_bytes.get(), 320);
    assert_eq!(report.network.receive_bps.unwrap().get(), 704);
    assert_eq!(report.network.send_bps.unwrap().get(), 1344);
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["memory"]["total_bytes"], "8589934592");
    assert_eq!(json["cpu_busy_bp"], 6000);
    assert_eq!(json["network"]["receive_bps"], "704");
    let raw = json.to_string();
    for name in ["eth0", "br0", "lo", "/proc", "/dev", "hwaddr"] {
        assert!(!raw.contains(name));
    }
}

#[test]
fn reset_of_one_counter_or_link_suppresses_only_unreliable_rates() {
    let t = Instant::now();
    let a = sample(t, CPU, &[("eth0", 100, 100), ("br0", 1, 1)]);
    for new in [
        vec![("eth0", 99, 101), ("br0", 1000, 1000)],
        vec![("eth0", 200, 200), ("veth1", 50, 50)],
        vec![("eth0", 200, 200)],
        vec![("eth0", 200, 200), ("br0", 10, 10), ("tun0", 0, 0)],
    ] {
        let b = sample(t + Duration::from_secs(1), b"cpu 100 2 3 1 0 0 0 0\n", &new);
        let report = b.since(&a).unwrap();
        assert!(report.cpu_busy_bp.is_none());
        assert!(report.network.receive_bps.is_none());
        assert!(report.network.send_bps.is_none());
        let json = serde_json::to_value(report).unwrap();
        assert!(json.get("cpu_busy_bp").is_none());
        assert!(json["network"].get("receive_bps").is_none());
        assert_eq!(report.memory.total_bytes.get(), 8_589_934_592);
    }
}

#[test]
fn no_ticks_and_only_loopback_are_not_reported_as_busy() {
    let t = Instant::now();
    let a = sample(t, CPU, &[("lo", 1000, 3000)]);
    let b = sample(t + Duration::from_secs(1), CPU, &[("lo", 8000, 4000)]);
    let report = b.since(&a).unwrap();
    assert_eq!(report.cpu_busy_bp, None);
    assert_eq!(report.network.receive_bps.unwrap().get(), 0);
    assert_eq!(report.network.sent_bytes.get(), 0);
}

#[test]
fn invalid_time_and_overflow_never_wrap_or_panic() {
    let t = Instant::now();
    let a = sample(t, CPU, &[("eth0", 0, 0)]);
    for elapsed in [
        Duration::ZERO,
        Duration::from_micros(999),
        Duration::from_millis(u64::from(u32::MAX) + 1),
    ] {
        let b = sample(t + elapsed, CPU, &[("eth0", 0, 0)]);
        assert_eq!(b.since(&a), Err(Error::Interval));
        assert_eq!(a.since(&b), Err(Error::Interval));
    }
    let huge=b"cpu 18446744073709551615 18446744073709551615 18446744073709551615 18446744073709551615 0 0 0 0";
    let b = sample(t + Duration::from_millis(1), huge, &[("eth0", u64::MAX, 2)]);
    let report = b.since(&a).unwrap();
    assert_eq!(report.cpu_busy_bp.unwrap().get(), 7500);
    assert_eq!(report.network.receive_bps, None);
    assert_eq!(report.network.send_bps.unwrap().get(), 16000);
    let b = sample(
        t + Duration::from_secs(1),
        CPU,
        &[("eth0", u64::MAX, 0), ("br0", 1, 0)],
    );
    assert_eq!(b.since(&a), Err(Error::Invalid));
}

#[test]
fn reject_partial_ambiguous_or_inconsistent_kernel_data() {
    let t = Instant::now();
    let links = net(&[("eth0", 1, 2)]);
    for bad in [
        b"cpu0 1 2 3 4 5 6 7 8".as_slice(),
        b"cpu 1 2 3 4 5 6 7",
        b"cpu 1 2 -3 4 5 6 7 8",
        b"cpu 1 2 3 4 5 6 7 8 18446744073709551616",
        b"cpu 1 2 3 4 5 6 7 8\ncpu0 1 2 3 4 5 6 7 8",
    ] {
        assert_eq!(
            Sample::from_proc(t, bad, MEMORY, &links, root()).err(),
            Some(Error::Invalid)
        );
    }
    for bad in [
        b"MemTotal: 0 kB\nMemAvailable: 0 kB".as_slice(),
        b"MemTotal: 50 kB\nMemAvailable: 60 kB",
        b"MemTotal: 50 kB\nMemFree: 12 kB",
        b"MemTotal: 50 kB\nMemAvailable: 12 MB",
        b"MemTotal: 50 kB\nMemAvailable: 12 kB\nMemTotal: 60 kB",
        b"MemTotal: 18446744073709551615 kB\nMemAvailable: 0 kB",
    ] {
        assert_eq!(
            Sample::from_proc(t, CPU, bad, &links, root()).err(),
            Some(Error::Invalid)
        );
    }
    for bad in [
        net(&[]),
        net(&[("a", 1, 2), ("a", 3, 4)]),
        net(&[("a\nb", 1, 2)]),
        format!("{HEADER}   eth0: 1 2").into_bytes(),
        b"arbitrary\ntext\n".to_vec(),
    ] {
        assert_eq!(
            Sample::from_proc(t, CPU, MEMORY, &bad, root()).err(),
            Some(Error::Invalid)
        );
    }
    for input in [
        (0, 1, 0, 0),
        (512, 0, 0, 0),
        (512, 1, 2, 1),
        (512, 3, 1, 2),
        (u64::MAX, 2, 0, 0),
    ] {
        assert_eq!(
            Filesystem::from_blocks(input.0, input.1, input.2, input.3),
            Err(Error::Invalid)
        );
    }
}

#[test]
fn proc_sources_and_root_usage_are_bounded() {
    let t = Instant::now();
    let huge = vec![0u8; 1024 * 1024 + 1];
    let links = net(&[("eth0", 1, 2)]);
    for (cpu, mem, net) in [
        (huge.as_slice(), MEMORY, links.as_slice()),
        (CPU, huge.as_slice(), links.as_slice()),
        (CPU, MEMORY, huge.as_slice()),
    ] {
        assert_eq!(
            Sample::from_proc(t, cpu, mem, net, root()).err(),
            Some(Error::Oversize)
        );
    }
    let invalid = Filesystem {
        used_bytes: root().total_bytes,
        ..root()
    };
    assert_eq!(
        Sample::from_proc(t, CPU, MEMORY, &links, invalid).err(),
        Some(Error::Invalid)
    );
}

#[test]
fn measurements_cross_the_real_protocol_and_stay_local_when_reporting_is_disabled() {
    use dn7_agent::{coordinator::Binding, protocol::Client};
    use dn7_protocol::agent::v1::{self as wire, Body, Direction::*, Message};
    use std::num::NonZeroU32;
    use uuid::Uuid;
    let t = Instant::now();
    let first = sample(t, CPU, &[("eth-personal", 10, 1)]);
    let second = sample(t + Duration::from_secs(30), CPU, &[("eth-personal", 20, 2)]);
    let report = second.since(&first).unwrap();
    assert!(report.cpu_busy_bp.is_none());
    for enabled in [false, true] {
        let binding = Binding {
            device: Uuid::new_v4().try_into().unwrap(),
            agent: Uuid::new_v4().try_into().unwrap(),
        };
        let mut client = Client::new(binding, enabled, t);
        let (h, bytes) = client.register(t).unwrap();
        let msg = wire::decode(ControlRequest, &bytes).unwrap();
        let Body::Register(reg) = msg.body else {
            panic!()
        };
        assert_eq!(reg.supports_metrics, enabled);
        let value = wire::Registered {
            control: wire::Control {
                binding: reg.binding,
                boot_id: reg.boot_id,
                control_id: Uuid::new_v4().to_string().parse().unwrap(),
            },
            heartbeat_ms: NonZeroU32::new(30_000).unwrap(),
        };
        let mut peer = wire::Presence::start(reg.binding, &reg, value, Duration::ZERO).unwrap();
        let ack = Message {
            request_id: msg.request_id,
            body: Body::Registered(value),
        };
        client
            .receive(h, &wire::encode(ControlReply, &ack).unwrap(), t)
            .unwrap();
        let period = Duration::from_secs(30);
        let bytes = client.heartbeat(h, Some(report), t + period).unwrap();
        assert!(
            !std::str::from_utf8(&bytes)
                .unwrap()
                .contains("eth-personal")
        );
        let msg = wire::decode(ControlRequest, &bytes).unwrap();
        let Body::Heartbeat(ping) = msg.body else {
            panic!()
        };
        peer.accept(&ping, period).unwrap();
        if enabled {
            assert_eq!(
                serde_json::to_value(ping.metrics.unwrap()).unwrap(),
                serde_json::to_value(report).unwrap()
            );
        } else {
            assert!(ping.metrics.is_none());
            assert!(!std::str::from_utf8(&bytes).unwrap().contains("metrics"));
        }
    }
}

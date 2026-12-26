use super::*;
use std::time::Duration;

fn counters(name: &str, rx: u64, tx: u64) -> Vec<u8> {
    format!(
        "Inter-| Receive | Transmit\nface |bytes a b c d e f g|bytes a b c d e f g\n\
        lo: 99 0 0 0 0 0 0 0 98 0 0 0 0 0 0 0\n\
        {name}: {rx} 0 0 0 0 0 0 0 {tx} 0 0 0 0 0 0 0\n"
    )
    .into_bytes()
}

fn host(at: Instant, net: [Vec<u8>; 2], indexes: [Option<u32>; 2]) -> Sample {
    let mut reads = net.into_iter();
    let mut lookup = indexes.into_iter();
    let mut sample = Sample::from_host(
        b"cpu 1 2 3 4 0 0 0 0",
        b"MemTotal: 128 kB\nMemAvailable: 64 kB",
        Filesystem::from_blocks(4096, 1000, 300, 270).unwrap(),
        || Ok(reads.next().unwrap()),
        |name| {
            assert_ne!(name, b"lo");
            lookup.next().unwrap()
        },
    )
    .unwrap();
    sample.at = at;
    sample.network_at = at;
    sample
}

fn snapshot(at: Instant, index: u32, rx: u64, tx: u64) -> Sample {
    let net = counters("eth0", rx, tx);
    host(at, [net.clone(), net], [Some(index); 2])
}

#[test]
fn cpu_capture_time_does_not_include_slow_network_probes() {
    let mut first_read = None;
    let sample = Sample::from_host(
        b"cpu 1 2 3 4 0 0 0 0",
        b"MemTotal: 128 kB\nMemAvailable: 64 kB",
        Filesystem::from_blocks(4096, 1000, 300, 270).unwrap(),
        || {
            if first_read.is_none() {
                first_read = Some(Instant::now());
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(counters("eth0", 2, 3))
        },
        |_| Some(7),
    )
    .unwrap();
    assert!(sample.at <= first_read.unwrap());
    assert!(sample.network_at > first_read.unwrap());
}

#[test]
fn rates_and_cpu_elapsed_use_their_respective_counter_intervals() {
    let at = Instant::now();
    let first = snapshot(at, 7, 2, 3);
    let mut second = snapshot(at + Duration::from_secs(2), 7, 5, 9);
    second.cpu.as_mut().unwrap()[0] += 3;
    second.network_at = at + Duration::from_secs(3);
    let report = second.since(&first).unwrap();
    assert_eq!(report.elapsed_ms.get(), 2_000);
    assert_eq!(report.cpu_busy_bp.unwrap().get(), 10_000);
    assert_eq!(report.network.receive_bps.unwrap().get(), 8);
    assert_eq!(report.network.send_bps.unwrap().get(), 16);
    for network_at in [at, at - Duration::from_millis(1)] {
        second.network_at = network_at;
        let report = second.since(&first).unwrap();
        assert_eq!(report.elapsed_ms.get(), 2_000);
        no_rates(report);
    }
}

#[test]
fn missing_cpu_counters_preserve_other_metrics_and_break_both_cpu_intervals() {
    let now = Instant::now();
    let read = |offset, cpu: &[u8]| {
        let mut sample = Sample::from_host(
            cpu,
            b"MemTotal: 128 kB\nMemAvailable: 64 kB",
            Filesystem::from_blocks(4096, 1000, 300, 270).unwrap(),
            || Ok(counters("eth0", 10 + offset, 20 + offset)),
            |_| Some(7),
        )
        .unwrap();
        sample.at = now + Duration::from_secs(offset);
        sample.network_at = sample.at;
        sample
    };
    let first = read(0, b"cpu 1 2 3 4 5 6 7 8");
    let baseline = read(2, b"cpu 3 2 3 4 5 6 7 8");
    let after = read(3, b"cpu 4 2 3 5 5 6 7 8");
    for cpu in [b"".as_slice(), b"cpu 1 2", &[b'1'; 1025]] {
        let failed = read(1, cpu);
        for report in [
            failed.since(&first).unwrap(),
            baseline.since(&failed).unwrap(),
        ] {
            let wire = dn7_protocol::agent::v1::Metrics::try_from(report).unwrap();
            assert_eq!(wire.cpu_busy_bp, None);
            assert!(
                serde_json::to_value(wire)
                    .unwrap()
                    .get("cpu_busy_bp")
                    .is_none()
            );
            assert_eq!(wire.memory.available_bytes.get(), 64 * 1024);
            assert_eq!(wire.root_filesystem.used_bytes.get(), 700 * 4096);
            assert_eq!(wire.network.receive_bps.unwrap().get(), 8);
            assert_eq!(wire.network.send_bps.unwrap().get(), 8);
        }
    }
    assert_eq!(
        after.since(&baseline).unwrap().cpu_busy_bp.unwrap().get(),
        5000
    );
}

#[test]
fn unreadable_required_counters_cannot_be_replaced_with_zero() {
    let root = Filesystem::from_blocks(4096, 1000, 300, 270).unwrap();
    let cpu = b"cpu 1 2 3 4 5 6 7 8";
    let mem = b"MemTotal: 128 kB\nMemAvailable: 64 kB";
    for failure in 0..2 {
        let mut reads = 0;
        let result = Sample::from_host(
            cpu,
            mem,
            root,
            || {
                reads += 1;
                if reads == failure + 1 {
                    Err(Error::Read)
                } else {
                    Ok(counters("eth0", 10, 20))
                }
            },
            |_| Some(7),
        );
        assert_eq!(result.err(), Some(Error::Read));
    }
    let net = || Ok(counters("eth0", 0, 0));
    assert_eq!(
        Sample::from_host(cpu, b"", root, net, |_| Some(7)).err(),
        Some(Error::Invalid)
    );
    assert_eq!(Filesystem::from_blocks(0, 0, 0, 0), Err(Error::Invalid));
}

fn no_rates(report: Report) {
    assert_eq!(report.network.receive_bps, None);
    assert_eq!(report.network.send_bps, None);
    let value =
        serde_json::to_value(dn7_protocol::agent::v1::Metrics::try_from(report).unwrap()).unwrap();
    assert_eq!(
        value["network"],
        serde_json::json!({
            "received_bytes":report.network.received_bytes,
            "sent_bytes":report.network.sent_bytes,
        })
    );
}

#[test]
fn same_name_and_higher_counters_do_not_bridge_a_recreated_interface() {
    let now = Instant::now();
    // Both procfs rows still say eth0 and both counters on the replacement
    // are already higher.
    let first = snapshot(now, 7, 100, 200);
    let mut next = snapshot(now + Duration::from_secs(1), 9, 900, 1100);
    next.cpu.as_mut().unwrap()[0] += 1;
    let report = next.since(&first).unwrap();
    assert_eq!(report.network.received_bytes.get(), 900);
    assert_eq!(report.network.sent_bytes.get(), 1100);
    assert_eq!(report.cpu_busy_bp.unwrap().get(), 10_000);
    assert_eq!(report.memory, next.memory);
    assert_eq!(report.root_filesystem, next.root);
    no_rates(report);
    let stable = snapshot(now + Duration::from_secs(2), 9, 905, 1101);
    let rates = stable.since(&next).unwrap().network;
    assert_eq!(rates.receive_bps.unwrap().get(), 40);
    assert_eq!(rates.send_bps.unwrap().get(), 8);
    assert_eq!(next.since(&stable), Err(Error::Interval));
}

#[test]
fn missing_or_changing_identity_invalidates_both_adjacent_intervals() {
    let now = Instant::now();
    let before = snapshot(now, 7, 1, 2);
    let after = snapshot(now + Duration::from_secs(3), 7, 7, 8);
    for indexes in [
        [None, None],
        [None, Some(7)],
        [Some(7), None],
        [Some(0), Some(0)],
        [Some(7), Some(8)],
    ] {
        let mixed = |offset| {
            host(
                now + Duration::from_secs(offset),
                [counters("eth0", 2, 3), counters("eth0", 4, 5)],
                indexes,
            )
        };
        let first = mixed(1);
        let next = mixed(2);
        no_rates(first.since(&before).unwrap());
        no_rates(next.since(&first).unwrap());
        no_rates(after.since(&next).unwrap());
    }
    let renamed = host(
        now + Duration::from_secs(1),
        [counters("veth1", 2, 3), counters("eth0", 4, 5)],
        [Some(7); 2],
    );
    let report = renamed.since(&before).unwrap();
    assert_eq!(report.network.received_bytes.get(), 4);
    no_rates(report);
}

#[test]
fn duplicate_indexes_are_invalid_and_distinct_indexes_follow_name_order() {
    let links = Interfaces::from([
        (b"eth0".as_slice().into(), [3, 4]),
        (b"br0".as_slice().into(), [1, 2]),
    ]);
    assert!(procfs::indexes(&links, |_| Some(9)).is_none());
    let ids = procfs::indexes(&links, |name| Some(if name == b"br0" { 11 } else { 7 })).unwrap();
    assert_eq!(ids.iter().map(|n| n.get()).collect::<Vec<_>>(), [11, 7]);
}

#[test]
fn a_single_overflow_still_preserves_the_other_rate_on_the_wire() {
    let now = Instant::now();
    let first = snapshot(now, 7, 0, 0);
    for (rx, tx) in [(u64::MAX, 2), (2, u64::MAX)] {
        let next = snapshot(now + Duration::from_millis(1), 7, rx, tx);
        let report = next.since(&first).unwrap();
        let wire = dn7_protocol::agent::v1::Metrics::try_from(report).unwrap();
        assert_eq!(
            wire.network.receive_bps.map(|v| v.get()),
            (rx == 2).then_some(16_000)
        );
        assert_eq!(
            wire.network.send_bps.map(|v| v.get()),
            (tx == 2).then_some(16_000)
        );
    }
}

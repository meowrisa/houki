//! A synthetic minute of 720p30 at 2.5 Mbps: what the stream itself costs, without a
//! real codec. Run with `--release --nocapture` for the numbers.

use crate::codec::picture;
use crate::harness::*;

#[test]
fn a_minute_of_720p30_does_not_allocate_per_packet() {
    let mut h = Harness::new(Options {
        height: 720,
        tiny: true,
        ..Options::default()
    });
    h.connect();
    // Two pictures in turn, so every frame is new without filling one each time.
    let pictures = [picture(1280, 720, 1), picture(1280, 720, 2)];
    let play = |h: &mut Harness, frames: u32| {
        for i in 0..frames {
            h.source.offer(pictures[i as usize % 2].clone());
            h.publisher.session.poll(h.now);
            // 30 frames a second on a millisecond clock.
            h.run(if i % 3 == 0 { 34 } else { 33 });
        }
    };
    play(&mut h, 90);
    h.publisher.cost = Cost::default();
    h.viewer.cost = Cost::default();
    let (packets, encoded) = (h.video_packets, h.codecs.log(|l| l.encoded));
    play(&mut h, 1800);
    let (packets, encoded) = (
        h.video_packets - packets,
        h.codecs.log(|l| l.encoded) - encoded,
    );
    assert!((1700..=1810).contains(&encoded), "{encoded}");
    assert!(packets >= 15_000, "{packets}");
    for (name, cost) in [("send", h.publisher.cost), ("receive", h.viewer.cost)] {
        eprintln!(
            "{name}: {:.1} ms CPU, {} datagrams, {} allocations moving them, {} in ticks and codec hand-offs, {encoded} frames",
            cost.time.as_secs_f64() * 1000.0,
            cost.packets,
            cost.packet_allocations,
            cost.frame_allocations,
        );
        assert_eq!(cost.packet_allocations, 0, "{name}");
    }
}

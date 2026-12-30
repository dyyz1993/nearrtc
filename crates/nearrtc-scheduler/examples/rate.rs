//! Line-oriented driver for network-lab/scripts/compare_rates.py.
use nearrtc_scheduler::{DeliveryFeedback, RateController};
use std::io::{self, BufRead};

fn main() {
    let mut args = std::env::args().skip(1);
    let [min, initial, max] = std::array::from_fn(|_| args.next().unwrap().parse().unwrap());
    let mut rate = match args.next().as_deref() {
        Some("--burst-video") => RateController::for_burst_video(min, initial, max),
        None => RateController::new(min, initial, max),
        _ => panic!("unexpected rate control mode"),
    };
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let mut fields = line.split_whitespace();
        let mut number = || fields.next().unwrap().parse::<u64>().unwrap();
        let f = DeliveryFeedback {
            now_us: number(),
            interval_us: number(),
            rtt_us: number(),
            received_bytes: number(),
            received_packets: number().try_into().unwrap(),
            lost_packets: number().try_into().unwrap(),
            min_transit_us: fields.next().unwrap().parse().ok(),
        };
        println!("{}", rate.update(f));
    }
}

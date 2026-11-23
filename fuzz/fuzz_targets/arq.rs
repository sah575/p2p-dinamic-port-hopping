//! Güvenilir kanal: keyfi MSG/ACK dizileri gönderen ve alan tarafı bozmamalı.
#![no_main]
use arbitrary::Arbitrary;
use hop_core::arq::{ArqReceiver, ArqSender};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
enum Op {
    Send { channel: u8, len: u16 },
    Poll { dt: u16, budget: u16 },
    Ack { cumulative: u64, largest: u64, delay: u16, bitmap: u64, dt: u16 },
    PathChange,
    Msg { channel: u8, seq: u64, idx: u16, cnt: u16, len: u16, dt: u16 },
    PollAck { dt: u16 },
}

fuzz_target!(|ops: Vec<Op>| {
    let mut tx = ArqSender::new();
    let mut rx = ArqReceiver::new();
    let mut now = 0u64;
    for op in ops {
        match op {
            Op::Send { channel, len } => {
                let _ = tx.send_message(channel, &vec![0u8; usize::from(len)]);
            }
            Op::Poll { dt, budget } => {
                now += u64::from(dt);
                let _ = tx.poll_frames(now, usize::from(budget));
            }
            Op::Ack { cumulative, largest, delay, bitmap, dt } => {
                now += u64::from(dt);
                tx.on_ack(cumulative, largest, delay, bitmap, now);
            }
            Op::PathChange => tx.on_path_change(),
            Op::Msg { channel, seq, idx, cnt, len, dt } => {
                now += u64::from(dt);
                let data = vec![1u8; usize::from(len) % 2048];
                let _ = rx.on_msg(channel, seq, idx, cnt, data, now);
            }
            Op::PollAck { dt } => {
                now += u64::from(dt);
                let _ = rx.poll_ack(now);
            }
        }
        let _ = tx.next_timeout();
        let _ = rx.take_delivered();
    }
});

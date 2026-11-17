//! Min, median and p99 of nanosecond samples, and the interleaved rounds that produce them.

use std::time::Instant;

/// `(min, median, p99)`; p99 by nearest rank.
pub fn stats(v: &[u64]) -> (u64, u64, u64) {
    let mut v = v.to_vec();
    v.sort_unstable();
    let n = v.len();
    (v[0], v[n / 2], v[(n * 99).div_ceil(100) - 1])
}

pub fn time(f: impl FnOnce()) -> u64 {
    let start = Instant::now();
    f();
    start.elapsed().as_nanos() as u64
}

/// One program of an interleaved measurement: a name and a closure that runs one round of it and returns
/// the nanoseconds it is to be charged.
pub type Program<'a> = (&'a str, Box<dyn FnMut() -> u64 + 'a>);

/// `n` rounds, each running every program once. The first program of a round rotates, so that none always
/// runs right after the same other one. Ten rounds of warm-up are not kept.
pub fn interleave(title: &str, n: usize, mut programs: Vec<Program<'_>>) -> Vec<Vec<u64>> {
    let p = programs.len();
    let mut samples = vec![Vec::with_capacity(n); p];
    for round in 0..n + 10 {
        for k in 0..p {
            let at = (round + k) % p;
            let ns = (programs[at].1)();
            if round >= 10 {
                samples[at].push(ns);
            }
        }
    }
    println!("TIMING {title} (n={n}, nanoseconds)");
    for ((name, _), s) in programs.iter().zip(&samples) {
        let (min, median, p99) = stats(s);
        println!("  {name:<28} min {min:>12} median {median:>12} p99 {p99:>12}");
    }
    samples
}

/// Prints a series gathered on the side of an interleaved measurement.
pub fn report(title: &str, name: &str, s: &[u64]) {
    let (min, median, p99) = stats(s);
    println!(
        "TIMING {title}: {name:<24} (n={}) min {min:>12} median {median:>12} p99 {p99:>12}",
        s.len()
    );
}

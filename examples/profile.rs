//! Development tool: times the steps behind the region picker on the
//! current desktop — the screen grab, the edge map, and a sweep of
//! `regions_at` over the whole screen. Nothing is saved.
//!
//! Usage: `profile [STEP]` (grid spacing of the sweep in pixels, default 8)

use std::time::{Duration, Instant};

use sharel::{capture, detect::EdgeMap};

fn main() -> anyhow::Result<()> {
    let step: usize = std::env::args()
        .nth(1)
        .map(|text| text.parse())
        .transpose()?
        .unwrap_or(8);
    let backend = capture::detect()?;
    let start = Instant::now();
    let shot = backend.capture()?;
    println!(
        "grab {}x{} with {} windows in {:?}",
        shot.image.width,
        shot.image.height,
        shot.windows.len(),
        start.elapsed()
    );

    let start = Instant::now();
    let map = EdgeMap::build(&shot.image);
    println!("edge map in {:?}", start.elapsed());

    let mut times: Vec<(Duration, i32, i32, usize)> = Vec::new();
    for y in (0..shot.image.height as i32).step_by(step) {
        for x in (0..shot.image.width as i32).step_by(step) {
            let screen = shot.screen_at(x, y);
            let limit = shot
                .windows
                .iter()
                .find(|window| window.contains(x, y))
                .map(|window| window.intersect(&screen))
                .unwrap_or(screen);
            let start = Instant::now();
            let regions = map.regions_at(x, y, limit);
            times.push((start.elapsed(), x, y, regions.len()));
        }
    }
    times.sort();
    let total: Duration = times.iter().map(|entry| entry.0).sum();
    let at = |fraction: f64| times[((times.len() - 1) as f64 * fraction) as usize].0;
    println!(
        "regions_at over {} points: mean {:?}, median {:?}, p99 {:?}, p99.9 {:?}",
        times.len(),
        total / times.len() as u32,
        at(0.5),
        at(0.99),
        at(0.999)
    );
    for (time, x, y, regions) in times.iter().rev().take(5) {
        println!("  slowest: {time:?} at ({x}, {y}), {regions} regions");
    }
    let slow = times
        .iter()
        .filter(|entry| entry.0 > Duration::from_millis(4))
        .count();
    println!(
        "points slower than 4 ms: {slow} ({:.2}%)",
        slow as f64 * 100.0 / times.len() as f64
    );
    Ok(())
}

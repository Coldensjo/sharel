//! Development tool: prints the regions the detector finds at a point of a
//! PNG screenshot. Usage: `regions shot.png X Y`

use sharel::{bitmap::Bitmap, detect::EdgeMap};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let image = Bitmap::decode_png(&std::fs::read(&args[1])?)?;
    let (x, y): (i32, i32) = (args[2].parse()?, args[3].parse()?);
    let start = std::time::Instant::now();
    let map = EdgeMap::build(&image);
    println!(
        "edge map for {}x{} in {:?}",
        image.width,
        image.height,
        start.elapsed()
    );
    let start = std::time::Instant::now();
    let regions = map.regions_at(x, y, map.bounds());
    println!(
        "{} regions at ({x}, {y}) in {:?}",
        regions.len(),
        start.elapsed()
    );
    for region in regions {
        println!("  {}x{} at {},{}", region.w, region.h, region.x, region.y);
    }
    Ok(())
}

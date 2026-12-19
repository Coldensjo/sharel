//! Development tool: saves a KWin screenshot of the whole workspace, to see
//! what a nested test session looks like. Usage: `shot out.png`

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("usage: shot OUT.png");
    let kde = sharel::kde::Kde::connect_as(None)?;
    let image = kde.capture_workspace(true)?;
    image.save_png(std::path::Path::new(&path))?;
    println!("{}x{}", image.width, image.height);
    Ok(())
}

//! Run as a temporary xtask example in the disposable baseline export.
#[path = "../src/initramfs.rs"]
mod initramfs;

use initramfs::{Origin, Policy, Provenance};
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let dir = std::env::args_os()
        .nth(1)
        .expect("missing staging directory");
    let dir = Path::new(&dir);
    let mut provenance = Provenance::default();
    for path in ["bin/fpcheck", "bin/latency"] {
        provenance.mark_prefix(path, Origin::TestFixture)?;
    }
    let manifest = initramfs::build(
        &dir.join("tree"),
        &dir.join("initramfs.cpio"),
        Policy::Test,
        &provenance,
    )?;
    for path in ["bin/fpcheck", "bin/latency", "bin/rtbench"] {
        let hash = initramfs::entry_sha256(&manifest, path)?.expect("missing binary");
        println!("{hash}  {path}");
    }
    Ok(())
}

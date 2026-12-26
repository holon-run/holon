//! Stop the daemon and all clients before running this offline operation.
fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    anyhow::ensure!(
        args.len() == 2 && args[0] == "--offline",
        "usage: recover_queue_injection_v152 --offline <runtime.sqlite>"
    );
    let backup = holon_storage::migrations::recover_queue_injection_v152(args[1].as_ref())?;
    println!("Verified backup: {}", backup.display());
    println!("Restored v152 marker; preserved hints must be revalidated against live queue and turn state.");
    Ok(())
}

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use indicatif::ProgressBar;

use crate::ble::{
    manager,
    transfer::{self, TransferOutcome},
};
use crate::compiler::{self, CompileOptions};

pub async fn run(
    file: &Path,
    device: Option<&str>,
    slot: u8,
    timeout: Duration,
    options: CompileOptions,
) -> Result<()> {
    // 1. Compile the Ruby source to bytecode.
    let source =
        fs::read_to_string(file).with_context(|| format!("failed to read {}", file.display()))?;
    let t0 = Instant::now();
    let bytecode = compiler::compile_ruby(&source, &file.to_string_lossy(), options)
        .with_context(|| format!("failed to compile {}", file.display()))?;
    transfer::validate_program_size(&bytecode)?;
    println!(
        "Compiled {} ({} bytes) in {} ms",
        file.display(),
        bytecode.len(),
        t0.elapsed().as_millis()
    );

    // 2. Discover and connect to the device.
    let spinner = ProgressBar::new_spinner();
    spinner.set_message("Searching for device...");
    spinner.enable_steady_tick(Duration::from_millis(100));

    let result = async {
        let peripheral = manager::find_device(timeout, device).await?;
        spinner.set_message("Connecting...");

        // 3. Transfer the bytecode and reLoad.
        manager::run_session(peripheral, async |conn| {
            spinner.finish_and_clear();
            let t1 = Instant::now();
            let outcome = transfer::transfer(conn, &bytecode, slot, Duration::from_secs(3)).await?;
            Ok::<_, anyhow::Error>((outcome, t1.elapsed().as_millis()))
        })
        .await
    }
    .await;
    spinner.finish_and_clear();

    let (outcome, transfer_ms) = result?;
    match outcome {
        TransferOutcome::Acknowledged => {
            println!("Transferred and reload sent in {transfer_ms} ms (OK slot:{slot})");
        }
        TransferOutcome::Unconfirmed => {
            println!("Transferred and reload sent in {transfer_ms} ms (device acknowledgement unconfirmed)");
        }
    }
    Ok(())
}

use std::time::Duration;

use anyhow::Result;

use crate::ble::{manager, protocol};

pub async fn run(device: Option<&str>, slot: Option<u8>, timeout: Duration) -> Result<()> {
    let peripheral = manager::find_device(timeout, device).await?;
    manager::run_session(peripheral, async |conn| {
        conn.write_program(&protocol::build_reset_command(slot))
            .await
    })
    .await?;

    match slot {
        Some(s) => println!("Sent reset for slot {s}."),
        None => println!("Sent reset (full reboot)."),
    }
    Ok(())
}

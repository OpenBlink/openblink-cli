use std::time::Duration;

use anyhow::Result;

use crate::ble::{manager, protocol};

pub async fn run(device: Option<&str>, timeout: Duration) -> Result<()> {
    let peripheral = manager::find_device(timeout, device).await?;
    manager::run_session(peripheral, async |conn| {
        conn.write_program(&protocol::build_reload_command()).await
    })
    .await?;

    println!("Sent reLoad (L).");
    Ok(())
}

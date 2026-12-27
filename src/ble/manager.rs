// SPDX-FileCopyrightText: Copyright (c) 2025 ViXion Inc. All Rights Reserved.
// SPDX-FileCopyrightText: Copyright (c) 2025-2026 OpenBlink All Rights Reserved.
// SPDX-License-Identifier: BSD-3-Clause

//! BLE connection management built on `btleplug`.
//!
//! Implements the device discovery, connection, MTU negotiation and
//! notification flow described by `openblink-webide`
//! (`public_html/js/ble-protocol.js`).

use std::collections::{hash_map::Entry, HashMap, HashSet};
use std::future::Future;
use std::hash::Hash;
use std::ops::AsyncFnOnce;
use std::pin::Pin;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use btleplug::api::{
    Central, CentralEvent, CentralState, CharPropFlags, Characteristic, Manager as _,
    Peripheral as _, ScanFilter, ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral, PeripheralId};
use futures::future::{join_all, FutureExt};
use futures::stream::{Stream, StreamExt};
use tokio::time::{sleep, timeout, Instant};
use uuid::Uuid;

use super::protocol;
use super::transfer::{ProgramStatuses, ProgramTransport};

/// Maximum time to wait for a single `connect()` to complete before giving up.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum time to wait for a notification subscription to be confirmed.
const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(5);
const DISCOVER_SERVICES_TIMEOUT: Duration = Duration::from_secs(15);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
const ZERO_ADDRESS: &str = "00:00:00:00:00:00";

/// Human-readable summary of a discovered peripheral.
#[derive(Debug)]
pub struct DeviceInfo {
    pub name: Option<String>,
    pub address: String,
    pub id: String,
    pub rssi: Option<i16>,
}

impl DeviceInfo {
    pub fn display_address(&self) -> &str {
        if self.address == ZERO_ADDRESS {
            &self.id
        } else {
            &self.address
        }
    }

    fn identifiers(&self) -> impl Iterator<Item = &str> {
        self.name
            .as_deref()
            .into_iter()
            .chain((self.address != ZERO_ADDRESS).then_some(self.address.as_str()))
            .chain([self.id.as_str()])
    }
}

async fn bounded<T>(
    duration: Duration,
    action: &str,
    operation: impl Future<Output = btleplug::Result<T>>,
) -> Result<T> {
    timeout(duration, operation)
        .await
        .with_context(|| format!("timed out after {duration:?} while attempting to {action}"))?
        .with_context(|| format!("failed to {action}"))
}

async fn scan_adapter(
    adapter: Adapter,
    duration: Duration,
) -> Result<Vec<(DeviceInfo, Peripheral)>> {
    if matches!(
        timeout(OPERATION_TIMEOUT, adapter.adapter_state()).await,
        Ok(Ok(CentralState::PoweredOff))
    ) {
        bail!("Bluetooth adapter is powered off");
    }

    let mut events = bounded(
        OPERATION_TIMEOUT,
        "open the BLE event stream",
        adapter.events(),
    )
    .await?;
    discard_queued_events(&mut events)?;
    let result = async {
        bounded(
            OPERATION_TIMEOUT,
            "start BLE scan",
            adapter.start_scan(ScanFilter {
                services: vec![protocol::SERVICE_UUID],
            }),
        )
        .await?;
        let observed = collect_sightings(events.map(advertised_device), sleep(duration)).await?;
        let peripherals = bounded(
            OPERATION_TIMEOUT,
            "read scan results",
            adapter.peripherals(),
        )
        .await?;
        Ok(peripherals
            .into_iter()
            .filter(move |peripheral| observed.contains(&peripheral.id())))
    }
    .await;
    let cleanup = bounded(OPERATION_TIMEOUT, "stop BLE scan", adapter.stop_scan()).await;
    let peripherals = match result {
        Ok(peripherals) => {
            cleanup?;
            peripherals
        }
        Err(err) => {
            if let Err(cleanup_err) = cleanup {
                tracing::warn!(error = %cleanup_err, "BLE scan cleanup failed");
            }
            return Err(err);
        }
    };
    Ok(join_all(peripherals.into_iter().map(describe_openblink))
        .await
        .into_iter()
        .flatten()
        .collect())
}

fn discard_queued_events(events: &mut (impl Stream + Unpin)) -> Result<()> {
    // BlueZ prepends synthesized discovery and service events for cached devices.
    let deadline = Instant::now() + OPERATION_TIMEOUT;
    while let Some(event) = events.next().now_or_never() {
        if event.is_none() {
            bail!("the BLE event stream ended before scanning");
        }
        if Instant::now() >= deadline {
            bail!("timed out draining events queued before scanning");
        }
    }
    Ok(())
}

fn advertised_device(event: CentralEvent) -> Option<PeripheralId> {
    match event {
        CentralEvent::DeviceDiscovered(id)
        | CentralEvent::DeviceUpdated(id)
        | CentralEvent::ServicesAdvertisement { id, .. }
        | CentralEvent::ManufacturerDataAdvertisement { id, .. }
        | CentralEvent::ServiceDataAdvertisement { id, .. } => Some(id),
        // For already-known BlueZ devices, RSSI property changes can be the
        // only scan event. BlueZ's read_rssi API does not emit this event.
        #[cfg(target_os = "linux")]
        CentralEvent::RssiUpdate { id, .. } => Some(id),
        _ => None,
    }
}

async fn collect_sightings<Id: Eq + Hash>(
    events: impl Stream<Item = Option<Id>>,
    end_of_scan: impl Future<Output = ()>,
) -> Result<HashSet<Id>> {
    tokio::pin!(events, end_of_scan);
    let mut observed = HashSet::new();
    loop {
        tokio::select! {
            biased;
            () = &mut end_of_scan => return Ok(observed),
            event = events.next() => match event {
                Some(Some(id)) => { observed.insert(id); }
                Some(None) => {}
                None => bail!("the BLE event stream ended during scanning"),
            },
        }
    }
}

async fn describe_openblink(peripheral: Peripheral) -> Option<(DeviceInfo, Peripheral)> {
    let props = bounded(
        OPERATION_TIMEOUT,
        "read peripheral properties",
        peripheral.properties(),
    )
    .await
    .ok()??;
    if !props.services.contains(&protocol::SERVICE_UUID)
        && !props
            .local_name
            .as_deref()
            .is_some_and(|name| name.starts_with(protocol::NAME_PREFIX))
    {
        return None;
    }
    let info = DeviceInfo {
        name: props.local_name,
        address: peripheral.address().to_string(),
        id: peripheral.id().to_string(),
        rssi: props.rssi,
    };
    Some((info, peripheral))
}

async fn discover(duration: Duration) -> Result<Vec<(DeviceInfo, Peripheral)>> {
    let manager = bounded(
        OPERATION_TIMEOUT,
        "initialize the BLE manager",
        Manager::new(),
    )
    .await?;
    let adapters = bounded(
        OPERATION_TIMEOUT,
        "enumerate BLE adapters",
        manager.adapters(),
    )
    .await?;
    if adapters.is_empty() {
        bail!("no Bluetooth adapter found");
    }

    let mut devices = Vec::new();
    let mut errors = Vec::new();
    let mut scanned = false;
    for (index, result) in join_all(
        adapters
            .into_iter()
            .map(|adapter| scan_adapter(adapter, duration)),
    )
    .await
    .into_iter()
    .enumerate()
    {
        match result {
            Ok(found) => {
                devices.extend(found);
                scanned = true;
            }
            Err(err) => errors.push(format!("adapter {}: {err:#}", index + 1)),
        }
    }
    if !scanned {
        bail!("failed to scan Bluetooth adapters: {}", errors.join("; "));
    }
    for error in errors {
        tracing::warn!("{error}");
    }
    Ok(deduplicate_sightings(devices))
}

fn deduplicate_sightings<T>(devices: Vec<(DeviceInfo, T)>) -> Vec<(DeviceInfo, T)> {
    let mut indices = HashMap::new();
    let mut unique: Vec<(DeviceInfo, T)> = Vec::new();
    for sighting in devices {
        let info = &sighting.0;
        let identity = (
            info.address == ZERO_ADDRESS,
            info.display_address().to_ascii_lowercase(),
        );
        match indices.entry(identity) {
            Entry::Vacant(entry) => {
                entry.insert(unique.len());
                unique.push(sighting);
            }
            Entry::Occupied(entry) => {
                let previous = &mut unique[*entry.get()];
                if info.rssi > previous.0.rssi {
                    *previous = sighting;
                }
            }
        }
    }
    unique
}

pub async fn scan(duration: Duration) -> Result<Vec<DeviceInfo>> {
    Ok(discover(duration)
        .await?
        .into_iter()
        .map(|(info, _)| info)
        .collect())
}

fn validate_selector(selector: &str) -> Result<()> {
    if selector.trim().is_empty() {
        bail!("device selector must not be empty or whitespace-only");
    }
    Ok(())
}

fn select_device<'a, T>(
    devices: &'a [(DeviceInfo, T)],
    selector: Option<&str>,
) -> Result<&'a (DeviceInfo, T)> {
    let selector_normalized = selector
        .map(|selector| {
            validate_selector(selector)?;
            Ok::<_, anyhow::Error>(selector.to_lowercase())
        })
        .transpose()?;

    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for candidate in devices {
        if let Some(selector) = &selector_normalized {
            let identifiers: Vec<_> = candidate.0.identifiers().map(str::to_lowercase).collect();
            if identifiers.contains(selector) {
                exact.push(candidate);
            } else if identifiers.iter().any(|name| name.contains(selector)) {
                partial.push(candidate);
            }
        } else {
            partial.push(candidate);
        }
    }
    let matches = if exact.is_empty() { partial } else { exact };
    match matches.as_slice() {
        [device] => Ok(device),
        [] => Err(match selector {
            Some(selector) => anyhow!("no OpenBlink device matched '{selector}'"),
            None => anyhow!("no OpenBlink devices found"),
        }),
        _ => {
            let candidates = matches
                .into_iter()
                .map(|(device, _)| {
                    format!(
                        "{} ({})",
                        device.name.as_deref().unwrap_or("(unknown)"),
                        device.display_address()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            bail!("multiple OpenBlink devices matched; use a unique --device: {candidates}");
        }
    }
}

pub async fn find_device(duration: Duration, selector: Option<&str>) -> Result<Peripheral> {
    if let Some(selector) = selector {
        validate_selector(selector)?;
    }
    let devices = discover(duration).await?;
    let (_, peripheral) = select_device(&devices, selector)
        .with_context(|| format!("could not select a device after scanning for {duration:?}"))?;
    Ok(peripheral.clone())
}

/// An established connection to an OpenBlink device.
pub struct Connection {
    peripheral: Peripheral,
    program: Characteristic,
    console: Characteristic,
    /// Negotiated MTU (device-reported ATT MTU minus 3, or the default).
    mtu: usize,
}

/// Runs connected work and attempts to disconnect even if setup or work fails.
pub async fn run_session<T>(
    peripheral: Peripheral,
    work: impl AsyncFnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let result = match Connection::open(&peripheral).await {
        Ok(connection) => work(&connection).await,
        Err(err) => Err(err),
    };
    if let Err(err) = bounded(
        OPERATION_TIMEOUT,
        "disconnect from the device",
        peripheral.disconnect(),
    )
    .await
    {
        tracing::warn!(error = %err, "BLE session cleanup failed");
    }
    result
}

impl Connection {
    /// Connects, discovers characteristics and negotiates the MTU.
    async fn open(peripheral: &Peripheral) -> Result<Self> {
        if !bounded(
            OPERATION_TIMEOUT,
            "check connection state",
            peripheral.is_connected(),
        )
        .await
        .unwrap_or(false)
        {
            bounded(
                CONNECT_TIMEOUT,
                "connect to the device",
                peripheral.connect(),
            )
            .await?;
        }
        bounded(
            DISCOVER_SERVICES_TIMEOUT,
            "discover GATT services",
            peripheral.discover_services(),
        )
        .await?;

        let chars = peripheral.characteristics();
        let find = |uuid: Uuid| chars.iter().find(|c| c.uuid == uuid).cloned();

        let program = find(protocol::PROGRAM_CHAR_UUID)
            .ok_or_else(|| anyhow!("program characteristic not found on device"))?;
        let console = find(protocol::CONSOLE_CHAR_UUID)
            .ok_or_else(|| anyhow!("console characteristic not found on device"))?;
        let mtu_char = find(protocol::MTU_CHAR_UUID);

        let mtu = negotiate_mtu(peripheral, mtu_char.as_ref()).await;

        Ok(Self {
            peripheral: peripheral.clone(),
            program,
            console,
            mtu,
        })
    }

    /// Writes a command to the Program characteristic.
    pub async fn write_program(&self, data: &[u8]) -> Result<()> {
        // Prefer acknowledged writes (ATT Write Request). A Write Without
        // Response gives btleplug no signal for when the bytes are actually
        // transmitted, so disconnecting right after a transfer can tear the link
        // down in the middle of an L2CAP fragmentation sequence; the device then
        // logs "Ignoring data for unknown channel ID" and drops the program
        // (see zephyrproject-rtos/zephyr#76737). With Write Response each chunk
        // is fully delivered and acknowledged before the next one is sent.
        let write_type = program_write_type(self.program.properties)?;
        bounded(
            OPERATION_TIMEOUT,
            "write to the program characteristic",
            self.peripheral.write(&self.program, data, write_type),
        )
        .await
    }

    /// Subscribes to `characteristic` only when it advertises NOTIFY or
    /// INDICATE, returning whether a subscription was actually established.
    ///
    /// Some OpenBlink firmware exposes the Program characteristic as write-only
    /// (no NOTIFY property, no CCCD). Calling `subscribe` on such a
    /// characteristic never completes, so we skip it instead of hanging.
    async fn subscribe_if_notifiable(
        &self,
        characteristic: &Characteristic,
        name: &str,
    ) -> Result<bool> {
        if !is_notifiable(characteristic) {
            return Ok(false);
        }
        bounded(
            SUBSCRIBE_TIMEOUT,
            &format!("subscribe to {name} notifications"),
            self.peripheral.subscribe(characteristic),
        )
        .await?;
        Ok(true)
    }

    /// Subscribes to console output notifications. Returns whether the console
    /// characteristic supports notifications.
    pub async fn subscribe_console(&self) -> Result<bool> {
        self.subscribe_if_notifiable(&self.console, "console").await
    }

    /// Returns the unified notification stream for all subscribed characteristics.
    pub async fn notifications(
        &self,
    ) -> Result<Pin<Box<dyn Stream<Item = ValueNotification> + Send>>> {
        bounded(
            OPERATION_TIMEOUT,
            "open the notification stream",
            self.peripheral.notifications(),
        )
        .await
    }
}

fn program_write_type(properties: CharPropFlags) -> Result<WriteType> {
    if properties.contains(CharPropFlags::WRITE) {
        Ok(WriteType::WithResponse)
    } else if properties.contains(CharPropFlags::WRITE_WITHOUT_RESPONSE) {
        Ok(WriteType::WithoutResponse)
    } else {
        bail!("device program characteristic does not support writes");
    }
}

fn is_notifiable(characteristic: &Characteristic) -> bool {
    characteristic
        .properties
        .intersects(CharPropFlags::NOTIFY | CharPropFlags::INDICATE)
}

impl ProgramTransport for Connection {
    fn max_write_len(&self) -> usize {
        self.mtu
    }

    async fn program_statuses(&self) -> Result<Option<ProgramStatuses>> {
        if !is_notifiable(&self.program) {
            return Ok(None);
        }
        let stream = self
            .notifications()
            .await?
            .filter_map(|notification| async move {
                (notification.uuid == protocol::PROGRAM_CHAR_UUID).then_some(notification.value)
            });
        Ok(Some(Box::pin(stream)))
    }

    async fn subscribe_program(&self) -> Result<()> {
        self.subscribe_if_notifiable(&self.program, "program")
            .await?;
        Ok(())
    }

    async fn write_program(&self, packet: &[u8]) -> Result<()> {
        Connection::write_program(self, packet).await
    }
}

/// Negotiates the MTU by reading the MTU characteristic (device ATT MTU minus
/// 3). Falls back to the default when the read fails or the value is too small.
async fn negotiate_mtu(peripheral: &Peripheral, mtu_char: Option<&Characteristic>) -> usize {
    let mut effective = protocol::DEFAULT_MTU;
    if let Some(c) = mtu_char {
        if let Ok(value) = bounded(
            OPERATION_TIMEOUT,
            "read the MTU characteristic",
            peripheral.read(c),
        )
        .await
        {
            if value.len() >= 2 {
                let device_mtu = u16::from_le_bytes([value[0], value[1]]) as usize;
                let reported = device_mtu.saturating_sub(3);
                if reported >= protocol::MIN_USABLE_MTU {
                    effective = reported;
                }
            }
        }
    }
    // The usable payload MTU is also bounded by the ATT MTU actually
    // negotiated with this host (`Peripheral::mtu()`). A device can advertise
    // a larger MTU characteristic than the negotiated link supports, which
    // would fragment Data chunks; cap at the negotiated size minus the
    // 3-byte ATT header. `mtu()` reports the default ATT MTU (23) both when
    // the real negotiation landed on the default and when the platform
    // cannot report it at all (e.g. BlueZ older than 5.62), so a 23 answer
    // is uninformative and must not shrink a larger device-reported value.
    let negotiated = peripheral.mtu() as usize;
    if negotiated > 23 && negotiated - 3 < effective {
        effective = negotiated - 3;
    }
    effective
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: Option<&str>, address: &str, id: &str) -> (DeviceInfo, ()) {
        (
            DeviceInfo {
                name: name.map(str::to_owned),
                address: address.to_owned(),
                id: id.to_owned(),
                rssi: None,
            },
            (),
        )
    }

    #[test]
    fn duplicate_sightings_of_one_board_keep_the_strongest_rssi() {
        let mut weak = device(Some("OpenBlink"), "AA:BB:CC:DD:EE:01", "adapter-1");
        weak.0.rssi = Some(-85);
        let mut strong = device(Some("OpenBlink"), "aa:bb:cc:dd:ee:01", "adapter-2");
        strong.0.rssi = Some(-55);
        let no_rssi = device(Some("OpenBlink"), "AA:BB:CC:DD:EE:01", "adapter-3");

        let unique = deduplicate_sightings(vec![no_rssi, strong, weak]);
        assert_eq!(unique.len(), 1);
        assert_eq!(select_device(&unique, None).unwrap().0.id, "adapter-2");
        assert_eq!(
            select_device(&unique, Some("OpenBlink")).unwrap().0.rssi,
            Some(-55)
        );
    }

    #[test]
    fn deduplicates_by_id_when_no_address_is_available() {
        let weaker = device(None, ZERO_ADDRESS, "board-1");
        let mut stronger = device(None, ZERO_ADDRESS, "board-1");
        stronger.0.rssi = Some(-80);
        let other = device(None, ZERO_ADDRESS, "board-2");

        let unique = deduplicate_sightings(vec![weaker, stronger, other]);
        assert_eq!(unique.len(), 2);
        assert_eq!(
            select_device(&unique, Some("board-1")).unwrap().0.rssi,
            Some(-80)
        );
    }

    #[tokio::test]
    async fn scan_collects_live_ids_but_discards_pre_scan_events() {
        let (sender, mut events) = futures::channel::mpsc::unbounded();
        sender.unbounded_send(Some("cached")).unwrap();
        discard_queued_events(&mut events).unwrap();

        for event in [None, Some("live"), Some("live")] {
            sender.unbounded_send(event).unwrap();
        }
        let (finished, end_of_scan) = futures::channel::oneshot::channel();
        let mut finished = Some(finished);
        let mut count = 0;
        let events = events.inspect(|_| {
            count += 1;
            if count == 3 {
                finished.take().unwrap().send(()).unwrap();
            }
        });
        let observed = collect_sightings(events, async { end_of_scan.await.unwrap() })
            .await
            .unwrap();
        assert_eq!(observed, HashSet::from(["live"]));
    }

    #[tokio::test]
    async fn scan_reports_a_closed_event_stream() {
        let mut events = futures::stream::empty::<Option<&str>>();
        assert!(discard_queued_events(&mut events)
            .unwrap_err()
            .to_string()
            .contains("ended before"));
        let err = collect_sightings(events, std::future::pending())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ended during"));
    }

    #[test]
    fn rejects_empty_selectors_and_discovery_results() {
        let devices = [device(None, "AA:BB:CC:DD:EE:FF", "id-1")];
        for selector in ["", " \t\n"] {
            assert!(select_device(&devices, Some(selector))
                .unwrap_err()
                .to_string()
                .contains("selector must not be empty"));
        }
        assert!(select_device::<()>(&[], None)
            .unwrap_err()
            .to_string()
            .contains("no OpenBlink devices found"));
        assert_eq!(select_device(&devices, None).unwrap().0.id, "id-1");
    }

    #[test]
    fn exact_matches_take_priority_and_partial_matches_are_case_insensitive() {
        let devices = [
            device(Some("OpenBlink-1234"), "AA:BB:CC:DD:EE:01", "host-id-1"),
            device(Some("OpenBlink"), "AA:BB:CC:DD:EE:02", "host-id-2"),
        ];
        for (selector, id) in [
            ("OPENBLINK", "host-id-2"),
            ("BLINK-12", "host-id-1"),
            ("aa:bb:cc:dd:ee:01", "host-id-1"),
            ("cc:dd:ee:02", "host-id-2"),
            ("HOST-ID-2", "host-id-2"),
        ] {
            assert_eq!(select_device(&devices, Some(selector)).unwrap().0.id, id);
        }
        for selector in ["Other", "aa:bb:cc:dd:ee:00"] {
            assert!(select_device(&devices, Some(selector))
                .unwrap_err()
                .to_string()
                .contains("no OpenBlink device matched"));
        }
        assert_eq!(devices[0].0.display_address(), "AA:BB:CC:DD:EE:01");
    }

    #[test]
    fn ambiguous_selection_lists_matching_devices() {
        let devices = [
            device(Some("OpenBlink"), "AA:BB:CC:DD:EE:01", "id-1"),
            device(Some("OpenBlink"), ZERO_ADDRESS, "id-2"),
        ];
        for selector in [None, Some("Blink"), Some("OpenBlink")] {
            let error = select_device(&devices, selector).unwrap_err().to_string();
            assert!(
                error.contains("multiple OpenBlink devices matched"),
                "{error}"
            );
            assert!(error.contains("OpenBlink (AA:BB:CC:DD:EE:01)"), "{error}");
            assert!(error.contains("OpenBlink (id-2)"), "{error}");
        }
    }

    #[test]
    fn uses_id_for_devices_without_an_address() {
        let devices = [device(None, ZERO_ADDRESS, "ABC-123")];
        assert_eq!(devices[0].0.display_address(), "ABC-123");
        for selector in ["abc-123", "bc-12"] {
            assert_eq!(
                select_device(&devices, Some(selector)).unwrap().0.id,
                "ABC-123"
            );
        }
        assert!(select_device(&devices, Some(ZERO_ADDRESS)).is_err());
    }

    #[test]
    fn selects_only_supported_program_write_types() {
        for flags in [
            CharPropFlags::WRITE,
            CharPropFlags::WRITE | CharPropFlags::WRITE_WITHOUT_RESPONSE,
        ] {
            assert!(matches!(
                program_write_type(flags).unwrap(),
                WriteType::WithResponse
            ));
        }
        assert!(matches!(
            program_write_type(CharPropFlags::WRITE_WITHOUT_RESPONSE).unwrap(),
            WriteType::WithoutResponse
        ));
        for flags in [CharPropFlags::empty(), CharPropFlags::NOTIFY] {
            assert!(program_write_type(flags)
                .unwrap_err()
                .to_string()
                .contains("does not support writes"));
        }
    }

    #[tokio::test]
    async fn bounds_backend_operations() {
        let err = bounded(
            Duration::ZERO,
            "finish a backend operation",
            std::future::pending::<btleplug::Result<()>>(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out after 0ns"));
    }
}

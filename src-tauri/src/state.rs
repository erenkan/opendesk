use std::sync::Arc;
use std::time::Duration;

use btleplug::api::Peripheral as _;
use btleplug::platform::Peripheral;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Mutex;
use tokio::time;

use crate::ble::manager::{scan_for_address, state_log_label, ConnectionState};
use crate::ble::BleController;
use crate::events::{DeskErrorPayload, EVT_ERROR};
use crate::reminder::ReminderController;

/// How many back-to-back reconnect attempts the watchdog makes before
/// giving up and parking at `Disconnected` until the user reconnects
/// manually.
const MAX_RECONNECT_ATTEMPTS: u32 = 5;

pub struct AppState {
    pub controller: Arc<Mutex<BleController>>,
    pub reminder: Arc<ReminderController>,
}

impl AppState {
    pub fn new(app: AppHandle) -> Self {
        Self {
            controller: Arc::new(Mutex::new(BleController::new(app))),
            reminder: Arc::new(ReminderController::new()),
        }
    }

    /// Background watchdog. macOS CoreBluetooth goes silent on sleep/wake —
    /// no `didDisconnectPeripheral` fires, so the app thinks it's still
    /// Connected while the link is dead. We poll `is_connected()` every 5 s
    /// (3 s timeout to survive a stale CBPeripheral that hangs on query per
    /// btleplug #25), emit `Reconnecting { attempt }` so the UI can show
    /// progress, then drive a reconnect.
    ///
    /// Lock discipline — the reconnect runs in three phases so user
    /// commands (especially `disconnect`) stay responsive during the ~6 s
    /// scan window:
    ///   (A) short lock: mark Reconnecting + force_stale
    ///   (B) no lock:     adapter scan for the last known address
    ///   (C) short lock: install the peripheral (connect + discover +
    ///                   subscribe + DPG handshake)
    ///
    /// On `MAX_RECONNECT_ATTEMPTS` back-to-back failures we park at
    /// `Disconnected` + surface a toast — the user drives the next retry.
    pub async fn run_reconnect_loop(app: AppHandle) {
        let ctrl_arc = {
            let state = app.state::<AppState>();
            state.controller.clone()
        };

        let mut ticker = time::interval(Duration::from_secs(5));
        ticker.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        ticker.tick().await; // skip the immediate first fire

        let mut attempt: u32 = 0;

        loop {
            ticker.tick().await;

            let (step, peripheral, session) = {
                let ctrl = ctrl_arc.lock().await;
                let step = next_step(ctrl.state());
                (step, ctrl.peripheral_clone(), ctrl.session())
            };
            match (step, &peripheral) {
                (Step::Probe, Some(peripheral)) => {
                    // Off-lock: a dead handle can take seconds to answer.
                    if link_is_alive(peripheral).await {
                        attempt = 0;
                        continue;
                    }
                }
                (Step::Retry, _) => {}
                _ => {
                    attempt = 0;
                    continue;
                }
            }

            // Phase A — short lock: drop the dead session, show progress.
            let address = {
                let mut ctrl = ctrl_arc.lock().await;
                let step = next_step(ctrl.state());
                let still_ours = match step {
                    Step::Probe => probe_still_applies(ctrl.state(), ctrl.session(), session),
                    Step::Retry => true,
                    Step::Idle => false,
                };
                let address = ctrl.last_connected_address().map(String::from);
                let (true, Some(address)) = (still_ours, address) else {
                    attempt = 0;
                    continue;
                };
                attempt += 1;
                log::warn!("watchdog: link lost, reconnect {attempt}/{MAX_RECONNECT_ATTEMPTS}");
                if step == Step::Probe {
                    ctrl.force_stale().await;
                }
                ctrl.mark_reconnecting(attempt);
                address
            };

            // If the link is half alive, the desk keeps it and never advertises,
            // so the scan below would not find it. Let go first.
            if let Some(old) = peripheral {
                let _ = time::timeout(Duration::from_secs(2), old.disconnect()).await;
            }

            // Phase B — no lock: slow adapter scan. `disconnect()` and other
            // commands can interleave here.
            let scan = scan_for_address(&address).await;

            // Phase C — lock: install, unless the user took over during B.
            let mut ctrl = ctrl_arc.lock().await;
            if next_step(ctrl.state()) != Step::Retry {
                log::info!(
                    "watchdog: state changed during scan ({}), standing down",
                    state_log_label(ctrl.state())
                );
                attempt = 0;
                continue;
            }
            let result = match scan {
                Ok(peripheral) => ctrl.install_peripheral(peripheral).await,
                Err(e) => Err(e),
            };
            match result {
                Ok(info) => {
                    log::info!("watchdog: reconnected to {}", info.device);
                    attempt = 0;
                }
                Err(e) if attempt < MAX_RECONNECT_ATTEMPTS => {
                    log::warn!("watchdog: reconnect failed: {e}");
                    // Stay in Reconnecting so the next tick tries again.
                    ctrl.mark_reconnecting(attempt);
                }
                Err(e) => {
                    log::error!("watchdog: giving up after {attempt} attempts: {e}");
                    ctrl.force_stale().await;
                    let _ = app.emit(
                        EVT_ERROR,
                        DeskErrorPayload {
                            code: "reconnect_exhausted".into(),
                            message: format!(
                                "Could not reconnect after {attempt} attempts. \
                                 Reopen the panel to try again."
                            ),
                            recoverable: true,
                        },
                    );
                    attempt = 0;
                }
            }
        }
    }
}

/// CoreBluetooth keeps returning a cached `is_connected() == true` for minutes
/// after sleep/wake drops the link, so an RSSI read acts as the active check:
/// a live desk answers in <100 ms, a stale handle errors or hangs.
async fn link_is_alive(peripheral: &Peripheral) -> bool {
    let connected = time::timeout(Duration::from_secs(3), peripheral.is_connected()).await;
    if !matches!(connected, Ok(Ok(true))) {
        log::warn!("watchdog: is_connected: {connected:?}");
        return false;
    }
    // Two tries: one lost reading must not tear down a working link.
    for _ in 0..2 {
        let rssi = time::timeout(Duration::from_secs(2), peripheral.read_rssi()).await;
        if matches!(rssi, Ok(Ok(_))) {
            return true;
        }
        log::warn!("watchdog: rssi probe: {rssi:?}");
    }
    false
}

/// What the watchdog does on a tick.
#[derive(Debug, PartialEq)]
enum Step {
    Idle,
    Probe,
    Retry,
}

fn next_step(state: &ConnectionState) -> Step {
    match state {
        ConnectionState::Connected { .. } => Step::Probe,
        ConnectionState::Reconnecting { .. } => Step::Retry,
        _ => Step::Idle,
    }
}

/// The liveness probe runs without the lock. Its result only counts if the
/// session it looked at is still the current one.
fn probe_still_applies(state: &ConnectionState, current: u64, probed: u64) -> bool {
    matches!(state, ConnectionState::Connected { .. }) && current == probed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> ConnectionState {
        ConnectionState::Connected {
            device: "Desk".into(),
            address: "id".into(),
        }
    }

    #[test]
    fn dead_link_is_replaced_even_though_the_state_still_says_connected() {
        assert!(probe_still_applies(&connected(), 1, 1));
    }

    #[test]
    fn probe_is_ignored_after_a_newer_connection() {
        assert!(!probe_still_applies(&connected(), 2, 1));
    }

    #[test]
    fn probe_is_ignored_after_the_user_disconnects() {
        assert!(!probe_still_applies(&ConnectionState::Disconnected, 1, 1));
    }

    #[test]
    fn failed_reconnect_is_tried_again() {
        let state = ConnectionState::Reconnecting { attempt: 1 };
        assert_eq!(next_step(&state), Step::Retry);
    }

    #[test]
    fn nothing_happens_while_disconnected() {
        assert_eq!(next_step(&ConnectionState::Disconnected), Step::Idle);
    }
}

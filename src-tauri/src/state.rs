use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use btleplug::api::Peripheral as _;
use btleplug::platform::Peripheral;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex, Notify};
use tokio::time;

use crate::ble::errors::DeskError;
use crate::ble::manager::{known_desk, state_log_label, ConnectionState};
use crate::ble::BleController;
use crate::events::{DeskErrorPayload, EVT_ERROR};
use crate::reminder::ReminderController;

/// How many connections in a row may fail before the watchdog gives up. Waiting
/// for a silent desk is not a failure.
const MAX_RECONNECT_ATTEMPTS: u32 = 5;
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(60);
/// When to tell the user about the Bluetooth button on the desk.
const HINT_AFTER: Duration = Duration::from_secs(30);

pub struct AppState {
    pub controller: Arc<Mutex<BleController>>,
    /// Makes the watchdog act now instead of on its next tick.
    wake: Arc<Notify>,
    pub reminder: Arc<ReminderController>,
}

impl AppState {
    pub fn new(app: AppHandle) -> Self {
        Self {
            controller: Arc::new(Mutex::new(BleController::new(app))),
            wake: Arc::new(Notify::new()),
            reminder: Arc::new(ReminderController::new()),
        }
    }

    /// Connect to a desk we know, whenever it shows up. Restarts the wait if
    /// one is running, because a Bluetooth reset silently kills its request.
    pub async fn auto_connect(&self, address: String) {
        self.controller.lock().await.wait_for(address);
        self.wake.notify_one();
    }

    /// Background watchdog. macOS CoreBluetooth goes silent on sleep/wake —
    /// no `didDisconnectPeripheral` fires, so the app thinks it's still
    /// Connected while the link is dead. We probe the link every 5 s, and
    /// reconnect in three phases so user commands (especially `disconnect`)
    /// stay responsive:
    ///   (A) short lock: drop the dead session, mark Reconnecting
    ///   (B) no lock:    wait for the desk, for as long as it takes
    ///   (C) lock:       discover, subscribe, DPG handshake
    ///
    /// An idle desk can stay silent for minutes, so (B) has no time limit; the
    /// user cancels with Disconnect. Only real failures count, and after
    /// `MAX_RECONNECT_ATTEMPTS` in a row we park at `Disconnected`.
    pub async fn run_reconnect_loop(app: AppHandle) {
        let (ctrl_arc, wake) = {
            let state = app.state::<AppState>();
            (state.controller.clone(), state.wake.clone())
        };

        let mut ticker = time::interval(Duration::from_secs(5));
        ticker.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        ticker.tick().await; // skip the immediate first fire

        let mut failures: u32 = 0;

        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                () = wake.notified() => {}
            }

            let (step, peripheral, session) = {
                let ctrl = ctrl_arc.lock().await;
                let step = next_step(ctrl.state());
                (step, ctrl.peripheral_clone(), ctrl.session())
            };
            match (step, &peripheral) {
                (Step::Probe, Some(peripheral)) => {
                    // Off-lock: a dead handle can take seconds to answer.
                    if link_is_alive(peripheral).await {
                        failures = 0;
                        continue;
                    }
                }
                (Step::Retry, _) => {}
                _ => {
                    failures = 0;
                    continue;
                }
            }

            // Phase A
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
                    failures = 0;
                    continue;
                };
                if step == Step::Probe {
                    log::warn!("watchdog: link lost");
                    ctrl.force_stale().await;
                }
                ctrl.mark_reconnecting(failures + 1);
                address
            };

            // If the link is half alive, the desk keeps it and never answers a
            // new request. Let go first.
            if let Some(old) = peripheral {
                let _ = time::timeout(Duration::from_secs(2), old.disconnect()).await;
            }

            // Phase B
            log::info!("watchdog: waiting for the desk");
            let connect = keep_asking(|| async {
                let peripheral = known_desk(&address).await?;
                peripheral.connect().await?;
                Ok::<_, DeskError>(peripheral)
            });
            let wanted = || async { next_step(ctrl_arc.lock().await.state()) == Step::Retry };
            let hint = async {
                time::sleep(HINT_AFTER).await;
                emit_error(
                    &app,
                    "desk_silent",
                    "Still looking for the desk. If it takes too long, press the \
                     Bluetooth button on the desk.",
                );
                std::future::pending::<()>().await;
            };
            let found = tokio::select! {
                found = run_while_wanted(connect, wanted) => found,
                () = wake.notified() => None,
                () = hint => None,
            };
            let Some(found) = found else {
                log::info!("watchdog: wait stopped");
                continue;
            };

            // Phase C — unless the user took over during B.
            let mut ctrl = ctrl_arc.lock().await;
            if next_step(ctrl.state()) != Step::Retry {
                log::info!(
                    "watchdog: state changed while waiting ({}), standing down",
                    state_log_label(ctrl.state())
                );
                failures = 0;
                continue;
            }
            let result = match found {
                Ok(peripheral) => ctrl.install_peripheral(peripheral).await,
                Err(e) => Err(e),
            };
            match result {
                Ok(info) => {
                    log::info!("watchdog: connected to {}", info.device);
                    failures = 0;
                }
                Err(e) => {
                    failures += 1;
                    log::warn!("watchdog: attempt {failures}/{MAX_RECONNECT_ATTEMPTS} failed: {e}");
                    if failures < MAX_RECONNECT_ATTEMPTS {
                        // Stay in Reconnecting so the next tick tries again.
                        ctrl.mark_reconnecting(failures + 1);
                    } else {
                        ctrl.force_stale().await;
                        emit_error(
                            &app,
                            "reconnect_exhausted",
                            "Could not connect to the desk. Reopen the panel to try again.",
                        );
                        failures = 0;
                    }
                }
            }
        }
    }
}

fn emit_error(app: &AppHandle, code: &str, message: &str) {
    let payload = DeskErrorPayload {
        code: code.into(),
        message: message.into(),
        recoverable: true,
    };
    let _ = app.emit(EVT_ERROR, payload);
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

/// Run `work` for as long as it takes. Gives up only when `wanted` says no.
async fn run_while_wanted<T, F>(work: impl Future<Output = T>, wanted: impl Fn() -> F) -> Option<T>
where
    F: Future<Output = bool>,
{
    tokio::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return Some(done),
            () = time::sleep(Duration::from_secs(1)) => {
                if !wanted().await {
                    return None;
                }
            }
        }
    }
}

/// Repeat a request that gets no answer. macOS can drop one without telling us,
/// and it listens harder during the first seconds of a new one.
async fn keep_asking<T, F>(ask: impl Fn() -> F) -> T
where
    F: Future<Output = T>,
{
    loop {
        if let Ok(answer) = time::timeout(ASK_AGAIN_AFTER, ask()).await {
            return answer;
        }
    }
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

    #[tokio::test(start_paused = true)]
    async fn a_silent_desk_is_awaited_for_as_long_as_it_takes() {
        let ten_minutes = time::sleep(Duration::from_secs(600));
        let found = run_while_wanted(ten_minutes, || async { true }).await;
        assert!(found.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_ends_soon_after_the_user_cancels() {
        let start = time::Instant::now();
        let cancelled = || async move { start.elapsed() < Duration::from_secs(3) };
        let found = run_while_wanted(std::future::pending::<()>(), cancelled).await;
        assert!(found.is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_died_silently_is_sent_again() {
        let asked = std::cell::Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            let answers = asked.get() == 3;
            async move {
                if !answers {
                    std::future::pending::<()>().await;
                }
            }
        };
        let answered = time::timeout(Duration::from_secs(600), keep_asking(ask)).await;
        assert!(answered.is_ok());
    }
}

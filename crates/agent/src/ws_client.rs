use anyhow::{Context, Result};
use common::messages::{
    ConfigPush, ConfigReload, FetchLogs, LockNow, NotifyUser, PairingAccepted, RemainingUpdate,
    ServerMessage, Unpair, UpdateAgent, MSG_CONFIG_PUSH, MSG_CONFIG_RELOAD, MSG_FETCH_LOGS,
    MSG_AGENT_HELLO, MSG_LOCK_NOW, MSG_NOTIFY_USER, MSG_PAIRING_ACCEPTED, MSG_REMAINING_UPDATE, MSG_UNPAIR,
    MSG_UPDATE_AGENT,
};
use common::protocol::WssMessage;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest, tungstenite::Message};

const BACKOFF_STEPS: &[u64] = &[5, 10, 30, 60, 120, 300];

/// A connection must stay up this long before the backoff starts over. A server
/// that accepts the WebSocket and then drops it straight away (cloud: unknown or
/// unactivated `cloud_account`) used to reset the backoff on every attempt, so a
/// misconfigured agent reconnected every 5 s forever.
const STABLE_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// How often the agent pings the server. The server answers every ping (a
/// WebSocket Pong plus a `pong` text message), so a live connection never goes
/// quiet for long.
const PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// With nothing received for this long the connection counts as dead (#53).
/// When the network drops (wifi off, cable out) the kernel keeps the socket
/// open and writes keep succeeding into its buffer: without this the agent
/// noticed only when TCP gave up retransmitting, about 16 minutes later, and
/// until then waited for server answers instead of enforcing offline.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

/// Longest wait between attempts while the server cannot be reached at all (no
/// network, server down). Only a server that accepts the connection and drops
/// it again backs off all the way to 300 s: waiting that long after a failed
/// connect kept the agent offline for up to 5 minutes after the wifi came back.
const MAX_RETRY_WHILE_UNREACHABLE: u64 = 30;

/// Every how many failed connects in a row the "cannot reach the server" hint is
/// logged (the first failure included): about every 5 min while unreachable.
const UNREACHABLE_HINT_EVERY: u32 = 10;

/// Seconds to wait before the next attempt.
fn retry_delay(idx: usize, connect_failed: bool) -> u64 {
    let delay = BACKOFF_STEPS[idx.min(BACKOFF_STEPS.len() - 1)];
    if connect_failed { delay.min(MAX_RETRY_WHILE_UNREACHABLE) } else { delay }
}

/// Backoff index to use after a connection that stayed up for `uptime`.
fn backoff_after_connection(idx: usize, uptime: std::time::Duration) -> usize {
    if uptime >= STABLE_AFTER { 0 } else { idx }
}

#[derive(Debug, Clone)]
pub enum ConnectionEvent {
    Connected,
    Disconnected,
}

pub struct WsClient {
    pub outbound_tx: mpsc::Sender<WssMessage>,
    pub inbound_rx: mpsc::Receiver<ServerMessage>,
    pub connection_rx: mpsc::Receiver<ConnectionEvent>,
}

pub fn spawn(server_url: String, auth_token: String) -> WsClient {
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<WssMessage>(64);
    let (inbound_tx, inbound_rx) = mpsc::channel::<ServerMessage>(64);
    let (connection_tx, connection_rx) = mpsc::channel::<ConnectionEvent>(8);

    tokio::spawn(async move {
        let mut backoff_idx = 0usize;
        let mut failed_in_row = 0u32;

        loop {
            let connect_failed;
            match connect_authenticated(&server_url, &auth_token).await {
                Ok((mut write, mut read)) => {
                    connect_failed = false;
                    failed_in_row = 0;
                    tracing::info!("WebSocket connected to {server_url}");
                    let connected_at = std::time::Instant::now();
                    let _ = connection_tx.send(ConnectionEvent::Connected).await;

                    let mut ping = tokio::time::interval(PING_INTERVAL);
                    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    let mut last_received = tokio::time::Instant::now();
                    // Nothing goes out before this connection's hello (see `wait_for_hello`).
                    let mut hello_sent = false;

                    loop {
                        tokio::select! {
                            _ = ping.tick() => {
                                if last_received.elapsed() >= READ_TIMEOUT {
                                    tracing::warn!(
                                        "Nothing received from the server for {}s, treating the connection as lost",
                                        last_received.elapsed().as_secs()
                                    );
                                    break;
                                }
                                if !send_within(&mut write, Message::Ping(Vec::new())).await {
                                    tracing::warn!("WebSocket ping failed, reconnecting");
                                    break;
                                }
                            }
                            Some(msg) = outbound_rx.recv() => {
                                if wait_for_hello(&mut hello_sent, &msg.msg_type) {
                                    tracing::debug!("Dropping {} queued before the hello", msg.msg_type);
                                    continue;
                                }
                                match msg.to_json() {
                                    Ok(json) => {
                                        if !send_within(&mut write, Message::Text(json)).await {
                                            tracing::warn!("WebSocket write failed, reconnecting");
                                            break;
                                        }
                                    }
                                    Err(e) => tracing::error!("Failed to serialize message: {e}"),
                                }
                            }
                            msg = read.next() => {
                                if matches!(msg, Some(Ok(_))) {
                                    last_received = tokio::time::Instant::now();
                                }
                                match msg {
                                    Some(Ok(Message::Text(text))) => {
                                        if is_pong(&text) {
                                            continue;
                                        }
                                        match parse_server_message(&text) {
                                            Ok(parsed) => { let _ = inbound_tx.send(parsed).await; }
                                            Err(e) => tracing::warn!("Failed to parse server message: {e}"),
                                        }
                                    }
                                    Some(Ok(Message::Ping(data))) => {
                                        let _ = send_within(&mut write, Message::Pong(data)).await;
                                    }
                                    Some(Ok(Message::Close(_))) | None => {
                                        tracing::warn!("WebSocket connection closed, reconnecting");
                                        break;
                                    }
                                    Some(Err(e)) => {
                                        tracing::warn!("WebSocket error: {e}, reconnecting");
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }

                    let _ = connection_tx.send(ConnectionEvent::Disconnected).await;

                    let uptime = connected_at.elapsed();
                    backoff_idx = backoff_after_connection(backoff_idx, uptime);
                    if uptime < STABLE_AFTER {
                        tracing::warn!(
                            "Server closed the connection {}s after connecting. If this computer \
                             uses ScreenGuard Cloud, check that cloud_account in \
                             /etc/screenguard/agent.toml is the email you signed up with \
                             (and that the account is activated).",
                            uptime.as_secs()
                        );
                    }
                }
                Err(e) => {
                    connect_failed = true;
                    tracing::warn!("WebSocket connection failed: {e}");
                    if failed_in_row.is_multiple_of(UNREACHABLE_HINT_EVERY) {
                        tracing::warn!(
                            "Cannot reach the server at {server_url}. If its address changed, \
                             pair this agent again with: {}",
                            crate::RESET_COMMAND
                        );
                    }
                    failed_in_row += 1;
                }
            }

            let delay = retry_delay(backoff_idx, connect_failed);
            tracing::info!("Reconnecting in {delay}s...");
            tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
            backoff_idx = (backoff_idx + 1).min(BACKOFF_STEPS.len() - 1);
        }
    });

    WsClient { outbound_tx, inbound_rx, connection_rx }
}

async fn connect_authenticated(
    url: &str,
    token: &str,
) -> Result<(
    impl SinkExt<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
)> {
    let mut request = url.into_client_request()?;
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {token}").parse()?,
    );

    let (stream, _) = connect_async(request)
        .await
        .with_context(|| format!("Failed to connect to {url}"))?;

    Ok(stream.split())
}

/// A write that cannot finish within this time means the connection is dead.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Send one message; false when it failed or did not finish in time. A dead
/// socket whose send buffer is full would otherwise block the loop forever.
async fn send_within(
    write: &mut (impl SinkExt<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin),
    msg: Message,
) -> bool {
    matches!(tokio::time::timeout(WRITE_TIMEOUT, write.send(msg)).await, Ok(Ok(())))
}

/// True when `msg_type` must be dropped because this connection's hello has not
/// gone out yet. The server closes a connection whose first message is not the
/// hello, and messages queued earlier (a heartbeat from before a restart, when
/// the agent still believed it was online, or from just before an outage) would
/// otherwise go out first. Nothing is lost: the reconnect sequence sends today's
/// usage total and the pending app requests again after the hello.
fn wait_for_hello(hello_sent: &mut bool, msg_type: &str) -> bool {
    if msg_type == MSG_AGENT_HELLO {
        *hello_sent = true;
    }
    !*hello_sent
}

/// The server's text reply to our pings: only keeps the connection alive.
fn is_pong(text: &str) -> bool {
    WssMessage::from_json(text).map(|m| m.msg_type == "pong").unwrap_or(false)
}

fn parse_server_message(text: &str) -> Result<ServerMessage> {
    let envelope = WssMessage::from_json(text)?;
    let msg = match envelope.msg_type.as_str() {
        MSG_CONFIG_PUSH => ServerMessage::ConfigPush(envelope.parse_payload::<ConfigPush>()?),
        MSG_REMAINING_UPDATE => {
            ServerMessage::RemainingUpdate(envelope.parse_payload::<RemainingUpdate>()?)
        }
        MSG_PAIRING_ACCEPTED => {
            ServerMessage::PairingAccepted(envelope.parse_payload::<PairingAccepted>()?)
        }
        MSG_LOCK_NOW => ServerMessage::LockNow(envelope.parse_payload::<LockNow>()?),
        MSG_NOTIFY_USER => ServerMessage::NotifyUser(envelope.parse_payload::<NotifyUser>()?),
        MSG_CONFIG_RELOAD => {
            let _ = envelope.parse_payload::<ConfigReload>();
            ServerMessage::ConfigReload
        }
        MSG_UNPAIR => {
            let _ = envelope.parse_payload::<Unpair>();
            ServerMessage::Unpair
        }
        MSG_FETCH_LOGS => {
            let _ = envelope.parse_payload::<FetchLogs>();
            ServerMessage::FetchLogs
        }
        MSG_UPDATE_AGENT => {
            let _ = envelope.parse_payload::<UpdateAgent>();
            ServerMessage::UpdateAgent
        }
        other => ServerMessage::Unknown(other.to_string()),
    };
    Ok(msg)
}

pub async fn send<T: serde::Serialize>(
    tx: &mpsc::Sender<WssMessage>,
    msg_type: &str,
    payload: &T,
) -> Result<()> {
    let msg = WssMessage::new(msg_type, payload)?;
    tx.send(msg).await.context("WebSocket send channel closed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn short_lived_connection_keeps_backing_off() {
        // Rejected right after connecting: the delay keeps growing to the cap.
        let mut idx = 0;
        for _ in 0..10 {
            idx = backoff_after_connection(idx, Duration::from_millis(200));
            idx = (idx + 1).min(BACKOFF_STEPS.len() - 1);
        }
        assert_eq!(BACKOFF_STEPS[idx], 300);
    }

    #[test]
    fn messages_before_the_hello_are_dropped() {
        let mut hello_sent = false;
        assert!(wait_for_hello(&mut hello_sent, "heartbeat"));
        assert!(wait_for_hello(&mut hello_sent, "app_request"));
        assert!(!wait_for_hello(&mut hello_sent, MSG_AGENT_HELLO));
        assert!(!wait_for_hello(&mut hello_sent, "heartbeat"));
        assert!(!wait_for_hello(&mut hello_sent, "usage_sync"));
    }

    #[test]
    fn server_pong_is_recognised() {
        let pong = WssMessage::new("pong", &serde_json::Value::Null).unwrap().to_json().unwrap();
        assert!(is_pong(&pong));
        let other = WssMessage::new("lock_now", &serde_json::Value::Null).unwrap().to_json().unwrap();
        assert!(!is_pong(&other));
        assert!(!is_pong("not json"));
    }

    #[test]
    fn unreachable_server_is_retried_at_least_every_30s() {
        let mut idx = 0;
        let mut delays = Vec::new();
        for _ in 0..8 {
            delays.push(retry_delay(idx, true));
            idx = (idx + 1).min(BACKOFF_STEPS.len() - 1);
        }
        assert_eq!(delays, vec![5, 10, 30, 30, 30, 30, 30, 30]);
    }

    #[test]
    fn rejecting_server_still_backs_off_to_300s() {
        assert_eq!(retry_delay(BACKOFF_STEPS.len() - 1, false), 300);
        assert_eq!(retry_delay(1, false), 10);
    }

    #[test]
    fn stable_connection_resets_backoff() {
        assert_eq!(backoff_after_connection(5, Duration::from_secs(61)), 0);
        assert_eq!(backoff_after_connection(5, Duration::from_secs(59)), 5);
    }
}

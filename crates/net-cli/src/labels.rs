//! Human-facing Chinese labels for `net-core` state enums.
//!
//! The domain enums stay presentation-free: `as_str()` and serde output are the
//! stable machine interface, while the CLI owns the human strings here.

use net_core::config::VirtualIp;
use net_core::config_path::ConfigSource;
use net_core::domain::{EngineState, GoingAwayReason, SessionState};
use net_core::reservation::ReservationState;

/// Chinese label for a config-stage reservation state (ticket 033).
pub fn reservation_state_zh(state: ReservationState) -> &'static str {
    match state {
        ReservationState::Offered => "半预留",
        ReservationState::Acknowledged => "半确认",
        ReservationState::Released => "已释放",
    }
}

/// One persistence marker, shared by the engine snapshot and the offline
/// reservation file so both listings use the same vocabulary (ticket 035).
///
/// `persisted` reports whether the entry is durable; `pending_broadcast` is the
/// separate "written offline, not yet broadcast" state.
pub fn reservation_persistence_zh(persisted: bool, pending_broadcast: bool) -> &'static str {
    match (persisted, pending_broadcast) {
        (false, _) => "未持久化（写盘失败，仍在内存中占用）",
        (true, true) => "已落盘，待广播",
        (true, false) => "已持久化",
    }
}

/// Render one reservation line shared by `reserve list` (engine and offline).
pub fn reservation_line_zh(
    assigned: VirtualIp,
    state: ReservationState,
    inviter: VirtualIp,
    owner: bool,
    persisted: bool,
    pending_broadcast: bool,
) -> String {
    let scope = if owner { "本机" } else { "远程" };
    format!(
        "  地址 {assigned}: {}（{scope}，邀请方 {inviter}，{}）",
        reservation_state_zh(state),
        reservation_persistence_zh(persisted, pending_broadcast)
    )
}

/// Chinese label for a config path source (SPEC §8.2, §11.2).
pub fn config_source_zh(source: ConfigSource) -> &'static str {
    match source {
        ConfigSource::Env => "环境变量 P2P_NET_CONFIG",
        ConfigSource::Explicit => "显式 --config",
        ConfigSource::SudoCaller => "sudo 调用者",
        ConfigSource::CurrentUser => "当前用户",
    }
}

/// Chinese label for a peer session state.
pub fn session_state_zh(state: SessionState) -> &'static str {
    match state {
        SessionState::Idle => "空闲",
        SessionState::Pairing => "配对中",
        SessionState::Connecting => "连接中",
        SessionState::Connected => "已连接",
        SessionState::Reconnecting => "重连中",
        SessionState::Failed => "失败",
        SessionState::Closed => "已关闭",
    }
}

/// Chinese label for the whole-engine state.
pub fn engine_state_zh(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting => "启动中",
        EngineState::Running => "运行中",
        EngineState::Stopping => "停止中",
        EngineState::Stopped => "已停止",
    }
}

/// The one Chinese reason phrase for a graceful leave, shared by every
/// ticket-040 surface so the two reasons never drift apart.
fn going_away_reason_zh(reason: GoingAwayReason) -> &'static str {
    match reason {
        GoingAwayReason::Shutdown => "对端已离线",
        GoingAwayReason::Disconnect => "对端已断开本连接",
        // The code-0 fallback cannot tell the two apart, so say only what is
        // known: the peer closed the session without a reason.
        GoingAwayReason::RemoteClosed => "对端已关闭本连接（未收到原因）",
    }
}

/// The reason suffix used by the `peers`/`status` state line (ticket 040).
///
/// This is a full phrase, not a bare state name: the caller wraps it as
/// “已配置、当前未连接（…）”.
pub fn going_away_state_text_zh(reason: GoingAwayReason) -> String {
    format!("{}，可 invite 重新配对", going_away_reason_zh(reason))
}

/// Event text for [`net_core::domain::Event::PeerLeft`] (ticket 040).
pub fn peer_left_event_zh(reason: GoingAwayReason) -> String {
    format!(
        "{}，会话已自动关闭（可直接 invite 重新配对）",
        going_away_reason_zh(reason)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_left_event_text_distinguishes_the_two_reasons() {
        assert_eq!(
            peer_left_event_zh(GoingAwayReason::Shutdown),
            "对端已离线，会话已自动关闭（可直接 invite 重新配对）"
        );
        assert_eq!(
            peer_left_event_zh(GoingAwayReason::Disconnect),
            "对端已断开本连接，会话已自动关闭（可直接 invite 重新配对）"
        );
        assert_eq!(
            going_away_state_text_zh(GoingAwayReason::Shutdown),
            "对端已离线，可 invite 重新配对"
        );
        assert_eq!(
            going_away_state_text_zh(GoingAwayReason::Disconnect),
            "对端已断开本连接，可 invite 重新配对"
        );
        // The close-code fallback cannot tell shutdown from disconnect, so it
        // must not claim either one (ticket 045 review).
        assert_eq!(
            peer_left_event_zh(GoingAwayReason::RemoteClosed),
            "对端已关闭本连接（未收到原因），会话已自动关闭（可直接 invite 重新配对）"
        );
        assert_eq!(
            going_away_state_text_zh(GoingAwayReason::RemoteClosed),
            "对端已关闭本连接（未收到原因），可 invite 重新配对"
        );
        // Both surfaces must derive from the same reason phrase.
        assert!(peer_left_event_zh(GoingAwayReason::Shutdown)
            .starts_with(going_away_reason_zh(GoingAwayReason::Shutdown)));
        assert!(going_away_state_text_zh(GoingAwayReason::Disconnect)
            .starts_with(going_away_reason_zh(GoingAwayReason::Disconnect)));
    }
}

//! Human-facing Chinese labels for `net-core` state enums.
//!
//! The domain enums stay presentation-free: `as_str()` and serde output are the
//! stable machine interface, while the CLI owns the human strings here.

use net_core::config_path::ConfigSource;
use net_core::domain::{EngineState, SessionState};
use net_core::reservation::ReservationState;

/// Chinese label for a config-stage reservation state (ticket 033).
pub fn reservation_state_zh(state: ReservationState) -> &'static str {
    match state {
        ReservationState::Offered => "半预留",
        ReservationState::Acknowledged => "半确认",
        ReservationState::Released => "已释放",
    }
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

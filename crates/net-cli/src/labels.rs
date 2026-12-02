//! Human-facing Chinese labels for `net-core` state enums.
//!
//! The domain enums stay presentation-free: `as_str()` and serde output are the
//! stable machine interface, while the CLI owns the human strings here.

use net_core::domain::{EngineState, SessionState};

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

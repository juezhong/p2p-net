//! Interactive command menu: one table drives parsing, the startup menu and
//! `help` (ticket 019, SPEC §11.4).
//!
//! Commands are the primary interface: `status`, `peers`, `invite`, `join`,
//! `disconnect`, `doctor`, `config`, `help`, `quit`. Numeric choices and old
//! aliases still parse for compatibility but are never shown in the menu.

use net_core::config::VirtualIp;

/// Actions reachable from the interactive command menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MenuAction {
    Status,
    Peers,
    Invite { peer: Option<VirtualIp> },
    Join,
    Reserve { action: ReserveAction },
    Disconnect { target: DisconnectTarget },
    Doctor,
    Config { action: ConfigAction },
    Help,
    Quit,
}

/// What `reserve` should do (ticket 033).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReserveAction {
    /// Allocate, persist `Offered`, broadcast and print the short credential.
    Create,
    /// Prompt for a `p2pack1:` receipt and advance to `Acknowledged`.
    Ack,
    /// Explicitly release a local reservation.
    Cancel { peer: VirtualIp },
    /// Locally forget an orphan remote reservation (after confirmation).
    Forget { inviter: VirtualIp, peer: VirtualIp },
}

/// What `disconnect` should close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DisconnectTarget {
    /// Bare `disconnect`: ask which configured peer to close.
    Select,
    /// `disconnect <IP>`: close exactly this peer.
    Peer(VirtualIp),
    /// `disconnect --all`: close every session but keep the engine and TUN.
    All,
}

/// Which `config` subcommand to run (ticket 018).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigAction {
    Path,
    Show,
    Init,
}

/// One command row: the usage shown to users and the human description. The
/// bare command is the first token of `usage`, which the parse test checks.
pub(super) struct CommandEntry {
    pub(super) usage: &'static str,
    pub(super) description: &'static str,
}

/// Every displayed command in startup-menu order.
///
/// `menu_text`, `help_text` and the parse test read this table, so a command
/// cannot be parseable but undocumented (or vice versa).
pub(super) const COMMANDS: &[CommandEntry] = &[
    CommandEntry {
        usage: "status",
        description: "查看引擎与 peer 状态",
    },
    CommandEntry {
        usage: "peers",
        description: "列出已配置 peer 与地址簿",
    },
    CommandEntry {
        usage: "invite [IP]",
        description: "生成连接 INVITE（复用配置或已确认预留地址，不分配新地址）",
    },
    CommandEntry {
        usage: "join",
        description: "加入网络（粘贴 INVITE）",
    },
    CommandEntry {
        usage: "reserve [ack|cancel|forget]",
        description: "配置阶段地址预留（不是连接阶段 invite）",
    },
    CommandEntry {
        usage: "disconnect <IP> | --all",
        description: "断开一个 peer 或全部 peer",
    },
    CommandEntry {
        usage: "doctor",
        description: "诊断 TUN、权限、配置与控制 socket",
    },
    CommandEntry {
        usage: "config [path|show|init]",
        description: "查看配置路径/内容，或初始化配置",
    },
    CommandEntry {
        usage: "help",
        description: "重新显示本命令菜单",
    },
    CommandEntry {
        usage: "quit",
        description: "退出（本次启动的引擎会询问是否停止）",
    },
];

/// Parse one command line.
///
/// Commands take precedence; numeric choices (`1`–`9`) and the old English or
/// Chinese aliases remain accepted for compatibility. An empty line refreshes
/// the status. Unknown input, bad arguments and invalid IPs return `None` so
/// the caller can echo them back.
pub(super) fn parse_menu(input: &str) -> Option<MenuAction> {
    let input = input.trim().to_lowercase();
    if input.is_empty() {
        return Some(MenuAction::Status);
    }
    let mut parts = input.split_whitespace();
    let head = parts.next()?;
    let rest: Vec<&str> = parts.collect();
    match head {
        "status" | "s" | "1" | "状态" => rest.is_empty().then_some(MenuAction::Status),
        "peers" | "peer" | "p" | "2" => rest.is_empty().then_some(MenuAction::Peers),
        "invite" | "create" | "c" | "3" | "创建" | "创建邀请" => match rest.as_slice() {
            [] => Some(MenuAction::Invite { peer: None }),
            [ip] => ip
                .parse()
                .ok()
                .map(|peer| MenuAction::Invite { peer: Some(peer) }),
            _ => None,
        },
        "join" | "j" | "4" | "加入" | "加入邀请" => {
            rest.is_empty().then_some(MenuAction::Join)
        }
        "reserve" => parse_reserve(&rest),
        "disconnect" | "d" | "5" | "断开" | "断开peer" => parse_disconnect(&rest),
        "disconnect-all" | "disconnect_all" | "a" | "all" | "6" | "全部断开" => {
            rest.is_empty().then_some(MenuAction::Disconnect {
                target: DisconnectTarget::All,
            })
        }
        "doctor" | "7" | "诊断" => rest.is_empty().then_some(MenuAction::Doctor),
        "config" => match rest.as_slice() {
            [] | ["path"] => Some(MenuAction::Config {
                action: ConfigAction::Path,
            }),
            ["show"] => Some(MenuAction::Config {
                action: ConfigAction::Show,
            }),
            ["init"] => Some(MenuAction::Config {
                action: ConfigAction::Init,
            }),
            _ => None,
        },
        "help" | "h" | "?" | "8" | "帮助" => rest.is_empty().then_some(MenuAction::Help),
        "quit" | "q" | "exit" | "9" | "退出" => rest.is_empty().then_some(MenuAction::Quit),
        _ => None,
    }
}

fn parse_disconnect(rest: &[&str]) -> Option<MenuAction> {
    let target = match rest {
        [] => DisconnectTarget::Select,
        ["--all"] | ["all"] => DisconnectTarget::All,
        [ip] => DisconnectTarget::Peer(ip.parse().ok()?),
        _ => return None,
    };
    Some(MenuAction::Disconnect { target })
}

/// Parse `reserve`, `reserve ack`, `reserve cancel <IP>` and
/// `reserve forget <INVITER> <IP>`. The receipt is not accepted here because
/// the parser lowercases input and base64url receipts are case-sensitive; the
/// menu prompts for it after `reserve ack`.
fn parse_reserve(rest: &[&str]) -> Option<MenuAction> {
    let action = match rest {
        [] => ReserveAction::Create,
        ["ack"] => ReserveAction::Ack,
        ["cancel", ip] => ReserveAction::Cancel {
            peer: ip.parse().ok()?,
        },
        ["forget", inviter, ip] => ReserveAction::Forget {
            inviter: inviter.parse().ok()?,
            peer: ip.parse().ok()?,
        },
        _ => return None,
    };
    Some(MenuAction::Reserve { action })
}

/// The full startup menu, printed once before the prompt.
pub(super) fn menu_text() -> String {
    let mut text = String::from("命令菜单（输入命令后回车；help 重新显示本菜单）：\n");
    for entry in COMMANDS {
        text.push_str(&format!("  {:<32} {}\n", entry.usage, entry.description));
    }
    text.push_str("提示符 p2p-net> ；quit 退出。\n");
    text
}

/// `help`: the same command list with the argument forms spelled out.
pub(super) fn help_text() -> String {
    let mut text = String::from("命令（参数可省略时使用默认行为）：\n");
    for entry in COMMANDS {
        text.push_str(&format!("  {:<32} {}\n", entry.usage, entry.description));
    }
    text.push_str(
        "提示：`invite` 为连接阶段，复用配置中的地址或已确认的地址预留，不分配新地址；`invite <IP>` 显式选择地址；`join` 粘贴一次 INVITE。\n",
    );
    text.push_str(
        "配置阶段地址预留：`reserve` 生成短入网凭证；`reserve ack` 粘贴回执；`reserve cancel <IP>` 显式释放；`reserve forget <邀请方> <IP>` 仅删除本机远程孤儿预留（需确认）。\n",
    );
    text
}

pub(super) fn print_menu() {
    print!("{}", menu_text());
}

pub(super) fn print_help() {
    print!("{}", help_text());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    #[test]
    fn parser_accepts_every_command_with_and_without_arguments() {
        let peer = ip("10.77.0.5");
        let cases = [
            ("", MenuAction::Status),
            ("status", MenuAction::Status),
            ("s", MenuAction::Status),
            ("1", MenuAction::Status),
            ("状态", MenuAction::Status),
            ("peers", MenuAction::Peers),
            ("peer", MenuAction::Peers),
            ("p", MenuAction::Peers),
            ("2", MenuAction::Peers),
            ("invite", MenuAction::Invite { peer: None }),
            ("create", MenuAction::Invite { peer: None }),
            ("c", MenuAction::Invite { peer: None }),
            ("3", MenuAction::Invite { peer: None }),
            ("invite 10.77.0.5", MenuAction::Invite { peer: Some(peer) }),
            ("INVITE 10.77.0.5", MenuAction::Invite { peer: Some(peer) }),
            ("join", MenuAction::Join),
            ("j", MenuAction::Join),
            ("4", MenuAction::Join),
            (
                "reserve",
                MenuAction::Reserve {
                    action: ReserveAction::Create,
                },
            ),
            (
                "reserve ack",
                MenuAction::Reserve {
                    action: ReserveAction::Ack,
                },
            ),
            (
                "reserve cancel 10.77.0.5",
                MenuAction::Reserve {
                    action: ReserveAction::Cancel {
                        peer: ip("10.77.0.5"),
                    },
                },
            ),
            (
                "reserve forget 10.77.0.1 10.77.0.5",
                MenuAction::Reserve {
                    action: ReserveAction::Forget {
                        inviter: ip("10.77.0.1"),
                        peer: ip("10.77.0.5"),
                    },
                },
            ),
            (
                "disconnect",
                MenuAction::Disconnect {
                    target: DisconnectTarget::Select,
                },
            ),
            (
                "d",
                MenuAction::Disconnect {
                    target: DisconnectTarget::Select,
                },
            ),
            (
                "5",
                MenuAction::Disconnect {
                    target: DisconnectTarget::Select,
                },
            ),
            (
                "disconnect 10.77.0.5",
                MenuAction::Disconnect {
                    target: DisconnectTarget::Peer(peer),
                },
            ),
            (
                "disconnect --all",
                MenuAction::Disconnect {
                    target: DisconnectTarget::All,
                },
            ),
            (
                "disconnect all",
                MenuAction::Disconnect {
                    target: DisconnectTarget::All,
                },
            ),
            (
                "disconnect-all",
                MenuAction::Disconnect {
                    target: DisconnectTarget::All,
                },
            ),
            (
                "6",
                MenuAction::Disconnect {
                    target: DisconnectTarget::All,
                },
            ),
            (
                "a",
                MenuAction::Disconnect {
                    target: DisconnectTarget::All,
                },
            ),
            (
                "全部断开",
                MenuAction::Disconnect {
                    target: DisconnectTarget::All,
                },
            ),
            ("doctor", MenuAction::Doctor),
            ("7", MenuAction::Doctor),
            ("诊断", MenuAction::Doctor),
            (
                "config",
                MenuAction::Config {
                    action: ConfigAction::Path,
                },
            ),
            (
                "config path",
                MenuAction::Config {
                    action: ConfigAction::Path,
                },
            ),
            (
                "config show",
                MenuAction::Config {
                    action: ConfigAction::Show,
                },
            ),
            (
                "config init",
                MenuAction::Config {
                    action: ConfigAction::Init,
                },
            ),
            ("help", MenuAction::Help),
            ("h", MenuAction::Help),
            ("?", MenuAction::Help),
            ("8", MenuAction::Help),
            ("帮助", MenuAction::Help),
            ("quit", MenuAction::Quit),
            ("q", MenuAction::Quit),
            ("exit", MenuAction::Quit),
            ("9", MenuAction::Quit),
            ("退出", MenuAction::Quit),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_menu(input), Some(expected), "input {input:?}");
        }
    }

    #[test]
    fn parser_is_trimmed_case_insensitive_and_rejects_bad_arguments() {
        assert_eq!(parse_menu("  STATUS  "), Some(MenuAction::Status));
        assert_eq!(parse_menu("\tQuIt\n"), Some(MenuAction::Quit));
        for input in [
            "0",
            "10",
            "status please",
            "invite nope",
            "invite 10.77.0.5 extra",
            "join now",
            "reserve now",
            "reserve ack extra",
            "reserve cancel",
            "reserve cancel nope",
            "reserve forget 10.77.0.1",
            "disconnect nope",
            "disconnect 10.77.0.5 extra",
            "config frob",
            "doctor please",
            "frobnicate",
        ] {
            assert_eq!(parse_menu(input), None, "input {input:?} must be rejected");
        }
    }

    /// Count the command rows, not incidental mentions in prose.
    fn command_rows(text: &str, usage: &str) -> usize {
        text.lines()
            .filter(|line| line.trim_start().starts_with(usage))
            .count()
    }

    #[test]
    fn menu_text_lists_every_command_once_without_numeric_choices() {
        let text = menu_text();
        for entry in COMMANDS {
            assert_eq!(
                command_rows(&text, entry.usage),
                1,
                "usage {:?} must have exactly one row in:\n{text}",
                entry.usage
            );
            assert!(
                text.contains(entry.description),
                "description for {:?} missing from:\n{text}",
                entry.usage
            );
        }
        assert!(text.contains("p2p-net>"), "prompt hint missing:\n{text}");
        assert!(
            !text.contains("1)") && !text.contains("数字"),
            "the startup menu must not be number-first:\n{text}"
        );
    }

    #[test]
    fn help_text_repeats_the_full_command_menu_with_argument_forms() {
        let help = help_text();
        for entry in COMMANDS {
            assert_eq!(
                command_rows(&help, entry.usage),
                1,
                "help must show {:?} once:\n{help}",
                entry.usage
            );
        }
        for needle in [
            "invite [IP]",
            "reserve [ack|cancel|forget]",
            "disconnect <IP>",
            "--all",
            "config [path|show|init]",
        ] {
            assert!(help.contains(needle), "help missing {needle:?}:\n{help}");
        }
    }

    #[test]
    fn every_command_entry_has_a_parseable_bare_command_and_description() {
        for entry in COMMANDS {
            let command = entry
                .usage
                .split_whitespace()
                .next()
                .expect("usage has a command");
            assert!(
                parse_menu(command).is_some(),
                "command {command:?} must parse"
            );
            assert!(
                !entry.description.is_empty(),
                "{command:?} needs a help description"
            );
        }
    }
}

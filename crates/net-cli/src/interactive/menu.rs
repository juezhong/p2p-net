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
    /// `peers rename <IP|名称> <新名称>` / `peers rename <IP|名称> --clear`.
    ///
    /// The target and name stay as text because a name is resolved against the
    /// engine's live snapshot, not a startup config (ticket 041).
    PeersRename {
        target: String,
        label: Option<String>,
    },
    Invite {
        /// Target text: a virtual IP or a local unique display name.
        target: Option<String>,
    },
    Join,
    /// "邀请新成员" wizard: chains config-stage reserve/receipt/ack with the
    /// connection-stage INVITE (ticket 037). It never auto-connects.
    Wizard,
    Reserve {
        action: ReserveAction,
    },
    Disconnect {
        target: DisconnectTarget,
    },
    Doctor,
    Config {
        action: ConfigAction,
    },
    Help,
    Quit,
}

/// What `reserve` should do (tickets 033/036).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReserveAction {
    /// Bare `reserve`: allocate only when no active local reservation exists.
    Create,
    /// Explicit `reserve new`: allocate even if a local reservation exists.
    New,
    /// Prompt for a `p2pack1:` receipt, or use the inline receipt verbatim.
    Ack { receipt: Option<String> },
    /// List local/remote active reservations (and released tombstones offline).
    List,
    /// Explicitly release a local reservation.
    Cancel { peer: VirtualIp },
    /// Locally forget an orphan remote reservation (after confirmation).
    Forget {
        inviter: VirtualIp,
        peer: VirtualIp,
        yes: bool,
    },
}

/// What `disconnect` should close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DisconnectTarget {
    /// Bare `disconnect`: ask which configured peer to close.
    Select,
    /// `disconnect <IP|名称>`: close exactly this target (resolved live).
    Peer(String),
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
        description:
            "查看引擎与 peer 状态（丢包按未知地址/对端离线/重连缓冲分开；发送不等于对端已收到）",
    },
    CommandEntry {
        usage: "peers [rename <IP|名称> <新名称>|--clear]",
        description: "列出已配置 peer 与地址簿；rename 只改本机显示名，不改变身份或对端",
    },
    CommandEntry {
        usage: "invite [IP|名称]",
        description:
            "裸 invite 始终列出候选并显式选择；invite <IP|名称> 复用该地址；活动会话需先 disconnect",
    },
    CommandEntry {
        usage: "join",
        description: "加入网络（粘贴 INVITE）",
    },
    CommandEntry {
        usage: "wizard",
        description: "邀请新成员向导：reserve → 回执 → reserve ack → 连接 INVITE（每步可取消）",
    },
    CommandEntry {
        usage: "reserve | reserve new",
        description: "新建配置阶段地址预留；已有本地预留时必须用 reserve new 显式新建",
    },
    CommandEntry {
        usage: "reserve ack | reserve ack <回执>",
        description: "粘贴加入方回传的 p2pack1: 回执（内联形式保留原始大小写）",
    },
    CommandEntry {
        usage: "reserve list",
        description: "列出本机/远程活跃预留及状态",
    },
    CommandEntry {
        usage: "reserve cancel <IP>",
        description: "邀请方显式释放地址预留",
    },
    CommandEntry {
        usage: "reserve forget <邀请方> <IP> [--yes]",
        description: "本机删除一条孤儿远程预留（需确认；--yes 跳过）",
    },
    CommandEntry {
        usage: "disconnect [<IP|名称> | --all]",
        description: "裸 disconnect 从活动会话列表显式选择；也可指定 peer 或断开全部",
    },
    CommandEntry {
        usage: "doctor",
        description: "诊断 TUN、权限、配置与控制 socket",
    },
    CommandEntry {
        usage: "config [path|show|init] | path | show",
        description: "查看配置路径/内容，或初始化配置（path/show 可省略 config）",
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
///
/// Only the command word and keyword arguments are folded to lowercase. The
/// inline `reserve ack <receipt>` argument keeps its original case because
/// `p2pack1:` receipts are case-sensitive base64url text (ticket 036).
pub(super) fn parse_menu(input: &str) -> Option<MenuAction> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Some(MenuAction::Status);
    }
    let mut parts = trimmed.split_whitespace();
    let head = parts.next()?;
    let rest_original: Vec<&str> = parts.collect();
    let rest_lower: Vec<String> = rest_original
        .iter()
        .map(|part| part.to_lowercase())
        .collect();
    let rest: Vec<&str> = rest_lower.iter().map(String::as_str).collect();
    match head.to_lowercase().as_str() {
        "status" | "s" | "1" | "状态" => rest.is_empty().then_some(MenuAction::Status),
        "peers" | "peer" | "p" | "2" => parse_peers(&rest_original),
        "invite" | "create" | "c" | "3" | "创建" | "创建邀请" => {
            match rest_original.as_slice() {
                [] => Some(MenuAction::Invite { target: None }),
                tokens => Some(MenuAction::Invite {
                    target: Some(tokens.join(" ")),
                }),
            }
        }
        "join" | "j" | "4" | "加入" | "加入邀请" => {
            rest.is_empty().then_some(MenuAction::Join)
        }
        "wizard" | "邀请新成员" => rest.is_empty().then_some(MenuAction::Wizard),
        "reserve" => parse_reserve(&rest_original),
        "disconnect" | "d" | "5" | "断开" | "断开peer" => parse_disconnect(&rest_original),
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
        // Ticket 036: intuitive engine-mode aliases that do not collide with
        // another command. `init`/`set-address` stay config-mode only.
        "path" => rest.is_empty().then_some(MenuAction::Config {
            action: ConfigAction::Path,
        }),
        "show" => rest.is_empty().then_some(MenuAction::Config {
            action: ConfigAction::Show,
        }),
        "help" | "h" | "?" | "8" | "帮助" => rest.is_empty().then_some(MenuAction::Help),
        "quit" | "q" | "exit" | "9" | "退出" => rest.is_empty().then_some(MenuAction::Quit),
        _ => None,
    }
}

fn is_keyword(token: &str, keyword: &str) -> bool {
    token.eq_ignore_ascii_case(keyword)
}

fn parse_peers(rest: &[&str]) -> Option<MenuAction> {
    match rest {
        [] => Some(MenuAction::Peers),
        [rename, args @ ..] if is_keyword(rename, "rename") => parse_peers_rename(args),
        _ => None,
    }
}

/// Parse `peers rename <IP|名称> <新名称>` or `... --clear`.
fn parse_peers_rename(args: &[&str]) -> Option<MenuAction> {
    let (target, value) = args.split_first()?;
    let label = match value {
        [] => return None,
        [clear] if is_keyword(clear, "--clear") => None,
        tokens if tokens.iter().any(|token| is_keyword(token, "--clear")) => return None,
        tokens => Some(tokens.join(" ")),
    };
    Some(MenuAction::PeersRename {
        target: (*target).to_string(),
        label,
    })
}

fn parse_disconnect(rest: &[&str]) -> Option<MenuAction> {
    let target = match rest {
        [] => DisconnectTarget::Select,
        [all] if is_keyword(all, "--all") || is_keyword(all, "all") => DisconnectTarget::All,
        tokens => DisconnectTarget::Peer(tokens.join(" ")),
    };
    Some(MenuAction::Disconnect { target })
}

/// One parsed `reserve` form, shared by the engine menu and the root-less
/// config-management parser so the grammar cannot drift (ticket 036).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ParsedReserve {
    /// Bare `reserve`.
    Create,
    /// `reserve new`.
    New,
    /// `reserve list`.
    List,
    /// `reserve ack` (prompt) or `reserve ack <receipt>` (inline).
    Ack(Option<String>),
    /// `reserve cancel <IP>`.
    Cancel(VirtualIp),
    /// `reserve forget <inviter> <IP> [--yes]`.
    Forget {
        inviter: VirtualIp,
        peer: VirtualIp,
        yes: bool,
    },
}

/// Parse every documented `reserve` form (ticket 036). Receipt text is passed
/// through unchanged so mixed-case `p2pack1:` payloads survive.
pub(super) fn parse_reserve_args(rest: &[&str]) -> Option<ParsedReserve> {
    let parsed = match rest {
        [] => ParsedReserve::Create,
        [new] if is_keyword(new, "new") => ParsedReserve::New,
        [list] if is_keyword(list, "list") => ParsedReserve::List,
        [ack] if is_keyword(ack, "ack") => ParsedReserve::Ack(None),
        [ack, receipt] if is_keyword(ack, "ack") => {
            ParsedReserve::Ack(Some((*receipt).to_string()))
        }
        [cancel, ip] if is_keyword(cancel, "cancel") => ParsedReserve::Cancel(ip.parse().ok()?),
        [forget, inviter, ip] if is_keyword(forget, "forget") => ParsedReserve::Forget {
            inviter: inviter.parse().ok()?,
            peer: ip.parse().ok()?,
            yes: false,
        },
        [forget, inviter, ip, yes] if is_keyword(forget, "forget") && is_keyword(yes, "--yes") => {
            ParsedReserve::Forget {
                inviter: inviter.parse().ok()?,
                peer: ip.parse().ok()?,
                yes: true,
            }
        }
        _ => return None,
    };
    Some(parsed)
}

/// Parse every documented `reserve` form into a menu action.
fn parse_reserve(rest: &[&str]) -> Option<MenuAction> {
    let action = match parse_reserve_args(rest)? {
        ParsedReserve::Create => ReserveAction::Create,
        ParsedReserve::New => ReserveAction::New,
        ParsedReserve::List => ReserveAction::List,
        ParsedReserve::Ack(receipt) => ReserveAction::Ack { receipt },
        ParsedReserve::Cancel(peer) => ReserveAction::Cancel { peer },
        ParsedReserve::Forget { inviter, peer, yes } => {
            ReserveAction::Forget { inviter, peer, yes }
        }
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
        "提示：裸 `invite` 为连接阶段，始终列出候选（IP + 名称 + 类型/状态）并要求显式选择，不自动复用、不设默认，空行取消；`invite <IP|名称>` 显式复用该地址；活动会话不在候选内，需先 `disconnect`。`join` 粘贴一次 INVITE。\n",
    );
    text.push_str(
        "裸 `disconnect` 同样始终列出当前活动会话（连接中/已连接/重连中/失败）并要求显式选择，单个也要选；空行取消，`disconnect --all` 断开全部。\n",
    );
    text.push_str(
        "配置阶段地址预留：`reserve` 新建（本机已有活跃本地预留时不重复分配）；`reserve new` 显式为另一个加入方新建；`reserve ack` 交互粘贴回执，`reserve ack <回执>` 内联粘贴并保留回执原始大小写；`reserve list` 查看；`reserve cancel <IP>` 显式释放；`reserve forget <邀请方> <IP> [--yes]` 仅删除本机远程孤儿预留。\n",
    );
    text.push_str(
        "邀请新成员：`wizard`（或 `邀请新成员`）串联 reserve → 回执 → reserve ack → 连接 INVITE，每步可取消；多个活跃预留时必须显式选择，不会自动连接。\n",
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
            (
                "peers rename 10.77.0.2 老王",
                MenuAction::PeersRename {
                    target: "10.77.0.2".to_string(),
                    label: Some("老王".to_string()),
                },
            ),
            (
                "PEERS RENAME 老王 老李",
                MenuAction::PeersRename {
                    target: "老王".to_string(),
                    label: Some("老李".to_string()),
                },
            ),
            (
                "peers rename 10.77.0.2 --clear",
                MenuAction::PeersRename {
                    target: "10.77.0.2".to_string(),
                    label: None,
                },
            ),
            ("invite", MenuAction::Invite { target: None }),
            ("create", MenuAction::Invite { target: None }),
            ("c", MenuAction::Invite { target: None }),
            ("3", MenuAction::Invite { target: None }),
            (
                "invite 10.77.0.5",
                MenuAction::Invite {
                    target: Some("10.77.0.5".to_string()),
                },
            ),
            (
                "INVITE 老王",
                MenuAction::Invite {
                    target: Some("老王".to_string()),
                },
            ),
            (
                "invite 10.77.0.5 extra",
                MenuAction::Invite {
                    target: Some("10.77.0.5 extra".to_string()),
                },
            ),
            ("join", MenuAction::Join),
            ("j", MenuAction::Join),
            ("4", MenuAction::Join),
            ("wizard", MenuAction::Wizard),
            ("邀请新成员", MenuAction::Wizard),
            (
                "reserve",
                MenuAction::Reserve {
                    action: ReserveAction::Create,
                },
            ),
            (
                "reserve new",
                MenuAction::Reserve {
                    action: ReserveAction::New,
                },
            ),
            (
                "reserve ack",
                MenuAction::Reserve {
                    action: ReserveAction::Ack { receipt: None },
                },
            ),
            (
                "reserve ack p2pack1:AQEC7Lo0o06JUdyfZEIQkYEoZg",
                MenuAction::Reserve {
                    action: ReserveAction::Ack {
                        receipt: Some("p2pack1:AQEC7Lo0o06JUdyfZEIQkYEoZg".to_string()),
                    },
                },
            ),
            (
                "RESERVE ACK p2pack1:AbCdEf",
                MenuAction::Reserve {
                    action: ReserveAction::Ack {
                        receipt: Some("p2pack1:AbCdEf".to_string()),
                    },
                },
            ),
            (
                "reserve list",
                MenuAction::Reserve {
                    action: ReserveAction::List,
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
                        yes: false,
                    },
                },
            ),
            (
                "reserve forget 10.77.0.1 10.77.0.5 --yes",
                MenuAction::Reserve {
                    action: ReserveAction::Forget {
                        inviter: ip("10.77.0.1"),
                        peer: ip("10.77.0.5"),
                        yes: true,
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
                    target: DisconnectTarget::Peer("10.77.0.5".to_string()),
                },
            ),
            (
                "disconnect 老王",
                MenuAction::Disconnect {
                    target: DisconnectTarget::Peer("老王".to_string()),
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
            (
                "path",
                MenuAction::Config {
                    action: ConfigAction::Path,
                },
            ),
            (
                "show",
                MenuAction::Config {
                    action: ConfigAction::Show,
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
            "join now",
            "reserve now",
            "reserve new extra",
            "reserve ack extra extra",
            "reserve list extra",
            "reserve cancel",
            "reserve cancel nope",
            "reserve forget 10.77.0.1",
            "reserve forget 10.77.0.1 10.77.0.5 maybe",
            "peers rename",
            "peers rename 10.77.0.2",
            "peers rename 10.77.0.2 --clear extra",
            "peers drop 10.77.0.2",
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
            "invite [IP|名称]",
            "peers [rename <IP|名称> <新名称>|--clear]",
            "reserve | reserve new",
            "reserve ack | reserve ack <回执>",
            "reserve list",
            "reserve cancel <IP>",
            "reserve forget <邀请方> <IP> [--yes]",
            "config [path|show|init] | path | show",
            "disconnect [<IP|名称> | --all]",
            "--all",
            "始终列出候选",
            "显式选择",
        ] {
            assert!(help.contains(needle), "help missing {needle:?}:\n{help}");
        }
        assert!(
            !help.contains("[ack|cancel|forget]"),
            "the vague reserve form must be gone:\n{help}"
        );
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

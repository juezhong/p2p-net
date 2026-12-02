//! Interactive menu: one metadata table drives parsing, the menu and help.

/// Actions reachable from the interactive menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuAction {
    Status,
    Peers,
    CreateInvite,
    JoinInvite,
    DisconnectPeer,
    DisconnectAll,
    Doctor,
    Help,
    Quit,
}

/// One menu row: the action, its number, aliases and human description.
///
/// Parsing, the numbered menu and `help` all read this table, so a new entry
/// cannot be parsed but missing from the documentation (or vice versa).
pub(super) struct MenuEntry {
    pub(super) action: MenuAction,
    pub(super) number: u8,
    pub(super) label: &'static str,
    pub(super) aliases: &'static [&'static str],
    pub(super) description: &'static str,
}

pub(super) const MENU: &[MenuEntry] = &[
    MenuEntry {
        action: MenuAction::Status,
        number: 1,
        label: "状态",
        aliases: &["s", "status", "状态"],
        description: "查看引擎与 peer 状态",
    },
    MenuEntry {
        action: MenuAction::Peers,
        number: 2,
        label: "peers",
        aliases: &["p", "peer", "peers"],
        description: "列出已配置 peer",
    },
    MenuEntry {
        action: MenuAction::CreateInvite,
        number: 3,
        label: "创建邀请",
        aliases: &["c", "create", "invite", "创建", "创建邀请"],
        description: "创建邀请：生成 INVITE → 粘贴 REPLY → 核对比较码",
    },
    MenuEntry {
        action: MenuAction::JoinInvite,
        number: 4,
        label: "加入邀请",
        aliases: &["j", "join", "加入", "加入邀请"],
        description: "加入邀请：粘贴 INVITE → 生成 REPLY → 核对比较码",
    },
    MenuEntry {
        action: MenuAction::DisconnectPeer,
        number: 5,
        label: "断开 peer",
        aliases: &["d", "disconnect", "断开", "断开peer"],
        description: "断开一个 peer",
    },
    MenuEntry {
        action: MenuAction::DisconnectAll,
        number: 6,
        label: "全部断开",
        aliases: &["a", "all", "disconnect-all", "disconnect_all", "全部断开"],
        description: "断开所有 peer（不停止引擎）",
    },
    MenuEntry {
        action: MenuAction::Doctor,
        number: 7,
        label: "doctor",
        aliases: &["doctor", "诊断"],
        description: "诊断 TUN、权限、配置与控制 socket",
    },
    MenuEntry {
        action: MenuAction::Help,
        number: 8,
        label: "帮助",
        aliases: &["h", "help", "?", "帮助"],
        description: "显示命令别名与帮助",
    },
    MenuEntry {
        action: MenuAction::Quit,
        number: 9,
        label: "退出",
        aliases: &["q", "quit", "exit", "退出"],
        description: "退出（若引擎由本次启动，会询问是否停止）",
    },
];

/// Parse one menu line. Accepts numbers, English aliases and Chinese labels;
/// an empty line refreshes the status. Returns `None` for unknown input so the
/// caller can echo it back.
pub(super) fn parse_menu(input: &str) -> Option<MenuAction> {
    let input = input.trim().to_lowercase();
    if input.is_empty() {
        return Some(MenuAction::Status);
    }
    let number = input.parse::<u8>().ok();
    MENU.iter()
        .find(|entry| {
            number == Some(entry.number) || entry.aliases.iter().any(|alias| *alias == input)
        })
        .map(|entry| entry.action)
}

pub(super) fn print_menu() {
    println!("交互菜单（数字或别名均可，help 查看全部别名）：");
    for entry in MENU {
        println!(
            "  {}) {:<12} {}",
            entry.number, entry.label, entry.description
        );
    }
}

pub(super) fn print_help() {
    println!("命令（数字或别名均可）：");
    for entry in MENU {
        let mut aliases = vec![entry.number.to_string()];
        aliases.extend(entry.aliases.iter().map(|alias| alias.to_string()));
        println!("  {:<28} {}", aliases.join(", "), entry.description);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_accepts_numbers_aliases_and_chinese() {
        let cases = [
            ("", MenuAction::Status),
            ("1", MenuAction::Status),
            ("s", MenuAction::Status),
            ("status", MenuAction::Status),
            ("状态", MenuAction::Status),
            ("2", MenuAction::Peers),
            ("p", MenuAction::Peers),
            ("peer", MenuAction::Peers),
            ("peers", MenuAction::Peers),
            ("3", MenuAction::CreateInvite),
            ("c", MenuAction::CreateInvite),
            ("create", MenuAction::CreateInvite),
            ("invite", MenuAction::CreateInvite),
            ("创建", MenuAction::CreateInvite),
            ("创建邀请", MenuAction::CreateInvite),
            ("4", MenuAction::JoinInvite),
            ("j", MenuAction::JoinInvite),
            ("join", MenuAction::JoinInvite),
            ("加入", MenuAction::JoinInvite),
            ("加入邀请", MenuAction::JoinInvite),
            ("5", MenuAction::DisconnectPeer),
            ("d", MenuAction::DisconnectPeer),
            ("disconnect", MenuAction::DisconnectPeer),
            ("断开", MenuAction::DisconnectPeer),
            ("断开peer", MenuAction::DisconnectPeer),
            ("6", MenuAction::DisconnectAll),
            ("a", MenuAction::DisconnectAll),
            ("all", MenuAction::DisconnectAll),
            ("disconnect-all", MenuAction::DisconnectAll),
            ("disconnect_all", MenuAction::DisconnectAll),
            ("全部断开", MenuAction::DisconnectAll),
            ("7", MenuAction::Doctor),
            ("doctor", MenuAction::Doctor),
            ("诊断", MenuAction::Doctor),
            ("8", MenuAction::Help),
            ("h", MenuAction::Help),
            ("help", MenuAction::Help),
            ("?", MenuAction::Help),
            ("帮助", MenuAction::Help),
            ("9", MenuAction::Quit),
            ("q", MenuAction::Quit),
            ("quit", MenuAction::Quit),
            ("exit", MenuAction::Quit),
            ("退出", MenuAction::Quit),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_menu(input), Some(expected), "input {input:?}");
        }
    }

    #[test]
    fn menu_is_trimmed_case_insensitive_and_rejects_unknown() {
        assert_eq!(parse_menu("  STATUS  "), Some(MenuAction::Status));
        assert_eq!(parse_menu("\tQuIt\n"), Some(MenuAction::Quit));
        assert_eq!(parse_menu("0"), None);
        assert_eq!(parse_menu("10"), None);
        assert_eq!(parse_menu("status please"), None);
        assert_eq!(parse_menu("frobnicate"), None);
    }

    #[test]
    fn every_menu_entry_parses_and_is_documented() {
        for entry in MENU {
            assert!(
                !entry.label.is_empty(),
                "{:?} needs a menu label",
                entry.action
            );
            assert!(
                !entry.description.is_empty(),
                "{:?} needs a help description",
                entry.action
            );
            assert_eq!(
                parse_menu(&entry.number.to_string()),
                Some(entry.action),
                "number {} must parse",
                entry.number
            );
            for alias in entry.aliases {
                assert_eq!(
                    parse_menu(alias),
                    Some(entry.action),
                    "alias {alias:?} must parse as {:?}",
                    entry.action
                );
            }
        }
    }
}

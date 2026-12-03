//! `p2p-net` CLI (SPEC §11). Subcommands: `run`, `pair`, `peers`, `status`,
//! `disconnect`, `config check` and `doctor`.

mod client;
mod config_cmd;
mod doctor;
mod interactive;
mod labels;
mod logging;
mod names;
mod run;

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{ArgGroup, Parser, Subcommand};
use net_core::config::VirtualIp;
use net_core::domain::PairAction;
use net_core::reservation::ReserveMode;

#[derive(Debug, Parser)]
#[command(name = "p2p-net", version, about = "安全的三层 P2P 虚拟网络")]
struct Cli {
    /// 配置文件或目录；目录（已存在或以 `/` 结尾）解析为 `<PATH>/config.toml`。
    ///
    /// 默认依次取 P2P_NET_CONFIG、sudo 调用者或当前用户的 XDG 路径。
    /// 全局选项，可用于 `config init/path/show/check`、`run`、`doctor` 与无子命令交互模式。
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    /// 子命令；省略时进入交互模式（SPEC §11）。
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 检查或校验配置。
    Config {
        #[command(subcommand)]
        action: ConfigCommands,
    },
    /// 在前台运行隧道，并提供本地控制 socket 服务。
    Run {
        /// 覆盖 TUN 接口名。
        #[arg(long, value_name = "NAME")]
        tun_name: Option<String>,
        /// 覆盖 TUN MTU（576..=1160）。
        #[arg(long, value_name = "N")]
        mtu: Option<u16>,
        /// 覆盖本节点的虚拟 IP。
        #[arg(long, value_name = "IP")]
        virtual_ip: Option<VirtualIp>,
        /// 在日志中显示 peer 地址和端口（从不显示密钥或数据包内容）。
        #[arg(long)]
        verbose: bool,
        /// 仅校验配置并做预检；不创建 TUN 或 socket。
        #[arg(long)]
        dry_run: bool,
    },
    /// 通过运行中的引擎驱动手动配对流程。
    #[command(group(ArgGroup::new("pair_action").required(true)))]
    Pair {
        /// 对端虚拟 IP 或本机显示名（如“老王”）；名称由引擎实时快照解析。
        peer: String,
        /// 生成本端的 INVITE。
        #[arg(long, group = "pair_action")]
        create: bool,
        /// 粘贴对端的 INVITE 文本（`-` 表示从 stdin 读取）。
        #[arg(
            long,
            value_name = "INVITE",
            group = "pair_action",
            allow_hyphen_values = true
        )]
        join: Option<String>,
        /// 粘贴对端的 REPLY 文本（`-` 表示从 stdin 读取）。
        #[arg(
            long,
            value_name = "REPLY",
            group = "pair_action",
            allow_hyphen_values = true
        )]
        reply: Option<String>,
        /// 自动确认本端比较码并连接（脚本/兼容用途；交互配对已自动确认）。
        #[arg(long, group = "pair_action")]
        confirm: bool,
        /// 中止本次配对（不连接）。
        #[arg(long, group = "pair_action")]
        reject: bool,
    },
    /// 配置阶段地址预留（不是连接阶段的 SDK `invite`）。
    ///
    /// 裸 `reserve` 在已有活跃本地预留时不会重复分配；`reserve new` 显式
    /// 为另一个加入方新建；`reserve ack [RECEIPT]` 粘贴或内联回执；
    /// `reserve list` 列出活跃预留；`reserve cancel` 显式释放；
    /// `reserve forget` 在本机删除一条孤儿远程预留。
    Reserve {
        #[command(subcommand)]
        action: Option<ReserveCommands>,
    },
    /// 列出已配置的 peer 及其实时会话状态，或修改本机显示名。
    ///
    /// 没有实时会话的 peer 标记为“已配置、当前未连接（可 invite 重新配对）”；列出 peer 从不表示它已被信任。
    /// `peers rename` 只写本机 `[[peers]] label`，名称不参与身份、信任、路由、地址分配或成员判定，允许重名。
    Peers {
        #[command(subcommand)]
        action: Option<PeersCommands>,
    },
    /// 显示来自运行中引擎的人类可读状态快照。
    ///
    /// 丢包计数为引擎启动以来累计，并分开显示未知地址、对端离线与非法包；
    /// 每 peer 的“重连缓冲丢弃”是本地重连策略（>50 ms），不代表链路质量。
    /// “发送”表示包已交给本地链路，不代表对端已收到。
    Status {
        /// 改为打印稳定的 `StatusSnapshot` JSON 字段。
        #[arg(long)]
        json: bool,
    },
    /// 关闭一个 peer 会话，或用 `--all` 关闭所有会话。
    ///
    /// TUN 设备和 `run` 进程保持运行，因此之后可以再次配对 peer。
    #[command(group(ArgGroup::new("disconnect_target").required(true)))]
    Disconnect {
        /// 要断开的 peer 虚拟 IP 或本机显示名。
        #[arg(group = "disconnect_target")]
        peer: Option<String>,
        /// 关闭全部 peer 会话，而非单个 peer。
        #[arg(long, group = "disconnect_target")]
        all: bool,
    },
    /// 诊断 TUN、能力、配置、控制 socket 与 DATAGRAM。
    Doctor,
}

#[derive(Debug, Subcommand)]
enum PeersCommands {
    /// 设置或清除某个已配置 peer 的本机显示名（仅本机、可重名、不是身份）。
    ///
    /// `<目标>` 可以是虚拟 IP 或本机唯一的显示名；目标按引擎实时状态解析。
    #[command(group(ArgGroup::new("rename_value").required(true)))]
    Rename {
        /// 已配置 peer 的虚拟 IP 或本机显示名。
        target: String,
        /// 新的本机显示名（去首尾空白、拒绝空/控制字符/IP 形名称、截断 64 字符）。
        #[arg(group = "rename_value")]
        label: Option<String>,
        /// 清除本机显示名；之后对端下一次 roster 可能重新填入 hostname。
        #[arg(long, group = "rename_value")]
        clear: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ReserveCommands {
    /// 显式新建：即使本机已有活跃本地预留，也为另一个加入方分配地址。
    New,
    /// 列出本机/远程活跃预留及状态。
    List,
    /// 粘贴加入方回传的 `p2pack1:` 回执，推进到半确认并广播。
    ///
    /// 省略 `RECEIPT` 时从 stdin 读取一行；内联回执保留原始大小写。
    Ack {
        /// 回执文本（省略时从 stdin 读取一行；`-` 表示读取全部 stdin）。
        #[arg(value_name = "RECEIPT", allow_hyphen_values = true)]
        receipt: Option<String>,
    },
    /// 邀请方显式释放某地址的本地预留（写 Released 后广播）。
    Cancel {
        /// 要释放的地址。
        peer: VirtualIp,
    },
    /// 成员在本机删除一条孤儿远程预留（不广播）。
    Forget {
        /// 原邀请方地址。
        inviter: VirtualIp,
        /// 要忘记的分配地址。
        peer: VirtualIp,
        /// 跳过交互确认（脚本使用）。
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommands {
    /// 选择邀请方/加入方并生成本机配置（无需 root）。
    ///
    /// `--config` 可指向目录；目录会写入 `<目录>/config.toml`。
    Init {
        /// 加入方直接指定邀请方给出的地址（`.2`–`.254`），跳过角色选择。
        #[arg(long, value_name = "ADDR")]
        address: Option<VirtualIp>,
    },
    /// 打印当前配置绝对路径与来源（`--config` 为目录时显示目录与最终文件）。
    Path,
    /// 打印配置内容（不显示 INVITE/REPLY）。
    Show,
    /// 校验配置文件。
    ///
    /// 配置有效时退出码为 0，无效时为 2。
    Check,
    /// 在尚未加入（peer 表为空）时纠正本机地址。
    SetAddress {
        /// 邀请方给出的地址（`.2`–`.254`）。
        address: VirtualIp,
    },
}

fn main() -> ExitCode {
    let Cli { config, command } = Cli::parse();
    match command {
        None => interactive::run(config.as_deref()),
        Some(Commands::Config { action }) => match action {
            ConfigCommands::Init { address } => config_cmd::init(config.as_deref(), address),
            ConfigCommands::Path => config_cmd::path(config.as_deref()),
            ConfigCommands::Show => config_cmd::show(config.as_deref()),
            ConfigCommands::Check => config_cmd::check(config.as_deref()),
            ConfigCommands::SetAddress { address } => {
                config_cmd::set_address(config.as_deref(), address)
            }
        },
        Some(Commands::Run {
            tun_name,
            mtu,
            virtual_ip,
            verbose,
            dry_run,
        }) => run::run(run::RunArgs {
            config,
            tun_name,
            mtu,
            virtual_ip,
            verbose,
            dry_run,
        }),
        Some(Commands::Pair {
            peer,
            create,
            join,
            reply,
            confirm,
            reject,
        }) => match pair_action(create, join, reply, confirm, reject) {
            Ok(action) => client::pair(&peer, action),
            Err(message) => {
                eprintln!("pair: {message}");
                ExitCode::from(2)
            }
        },
        Some(Commands::Peers { action }) => match action {
            None => client::peers(),
            Some(PeersCommands::Rename {
                target,
                label,
                clear,
            }) => client::rename_peer(&target, if clear { None } else { label }),
        },
        Some(Commands::Status { json }) => client::status(json),
        Some(Commands::Reserve { action }) => match action {
            None => client::reserve(ReserveMode::Bare),
            Some(ReserveCommands::New) => client::reserve(ReserveMode::New),
            Some(ReserveCommands::List) => client::reserve_list(),
            Some(ReserveCommands::Ack { receipt }) => match read_receipt(receipt) {
                Ok(receipt) => client::reserve_ack(receipt),
                Err(message) => {
                    eprintln!("reserve ack: {message}");
                    ExitCode::from(2)
                }
            },
            Some(ReserveCommands::Cancel { peer }) => client::reserve_cancel(peer),
            Some(ReserveCommands::Forget { inviter, peer, yes }) => {
                client::reserve_forget(inviter, peer, yes)
            }
        },
        Some(Commands::Disconnect { peer, all }) => client::disconnect(peer, all),
        Some(Commands::Doctor) => doctor::run(config.as_deref()),
    }
}

fn pair_action(
    create: bool,
    join: Option<String>,
    reply: Option<String>,
    confirm: bool,
    _reject: bool,
) -> Result<PairAction, String> {
    // clap's required `pair_action` group already enforces exactly one flag;
    // the fallback is only reachable from direct calls in tests.
    if create {
        Ok(PairAction::CreateInvite)
    } else if let Some(invite) = join {
        Ok(PairAction::JoinInvite {
            invite: read_text(invite)?,
        })
    } else if let Some(reply) = reply {
        Ok(PairAction::SubmitReply {
            reply: read_text(reply)?,
        })
    } else if confirm {
        Ok(PairAction::Confirm { accept: true })
    } else {
        Ok(PairAction::Confirm { accept: false })
    }
}

/// Read pairing text from stdin when the argument is `-`, so the text need
/// not enter shell history (SPEC §11).
fn read_text(value: String) -> Result<String, String> {
    if value != "-" {
        return Ok(value);
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|err| format!("无法从 stdin 读取配对文本: {err}"))?;
    Ok(text.trim().to_string())
}

/// `reserve ack` accepts an inline receipt or reads one line from stdin.
fn read_receipt(receipt: Option<String>) -> Result<String, String> {
    match receipt {
        Some(receipt) => read_text(receipt),
        None => {
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map_err(|err| format!("无法从 stdin 读取回执: {err}"))?;
            let receipt = line.trim().to_string();
            if receipt.is_empty() {
                return Err("未提供回执".to_string());
            }
            Ok(receipt)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(args)
    }

    #[test]
    fn help_text_is_chinese() {
        let error = parse(&["p2p-net", "--help"]).expect_err("--help exits with DisplayHelp");
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        let help = error.to_string();
        assert!(help.contains("安全"), "{help}");
        assert!(help.contains("诊断"), "{help}");
        assert!(help.contains("校验"), "{help}");

        let error = parse(&["p2p-net", "run", "--help"]).expect_err("run --help");
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        let help = error.to_string();
        assert!(help.contains("隧道"), "{help}");
        assert!(help.contains("覆盖"), "{help}");
        assert!(help.contains("预检"), "{help}");

        let mut command = Cli::command();
        let pair_help = command
            .find_subcommand_mut("pair")
            .expect("pair subcommand")
            .render_help()
            .to_string();
        assert!(pair_help.contains("配对"), "{pair_help}");
        assert!(pair_help.contains("自动确认"), "{pair_help}");
        assert!(
            !pair_help.contains("显示的比较码"),
            "manual pairing must not ask the user to compare codes: {pair_help}"
        );
    }

    #[test]
    fn no_subcommand_enters_interactive_mode() {
        let cli = parse(&["p2p-net"]).expect("bare invocation is valid");
        assert!(cli.command.is_none());
    }

    #[test]
    fn parses_run_overrides_and_dry_run() {
        let cli = parse(&[
            "p2p-net",
            "run",
            "--dry-run",
            "--tun-name",
            "p2pnet9",
            "--mtu",
            "1000",
            "--virtual-ip",
            "10.77.0.5",
        ])
        .expect("valid run command");
        match cli.command {
            Some(Commands::Run {
                tun_name,
                mtu,
                virtual_ip,
                dry_run,
                ..
            }) => {
                assert_eq!(tun_name.as_deref(), Some("p2pnet9"));
                assert_eq!(mtu, Some(1000));
                assert_eq!(virtual_ip, Some("10.77.0.5".parse().unwrap()));
                assert!(dry_run);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn pair_requires_exactly_one_action() {
        assert!(parse(&["p2p-net", "pair", "10.77.0.2"]).is_err());
        assert!(parse(&["p2p-net", "pair", "10.77.0.2", "--create", "--confirm"]).is_err());
        assert!(parse(&["p2p-net", "pair", "10.77.0.2", "--create"]).is_ok());
        assert!(parse(&["p2p-net", "pair", "10.77.0.2", "--reject"]).is_ok());
    }

    #[test]
    fn pair_join_accepts_the_stdin_marker() {
        let cli =
            parse(&["p2p-net", "pair", "10.77.0.2", "--join", "-"]).expect("stdin marker parses");
        match cli.command {
            Some(Commands::Pair { join, .. }) => assert_eq!(join.as_deref(), Some("-")),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn pair_actions_map_to_domain_commands() {
        assert_eq!(
            pair_action(true, None, None, false, false).unwrap(),
            PairAction::CreateInvite
        );
        assert_eq!(
            pair_action(false, Some("INVITE".to_string()), None, false, false).unwrap(),
            PairAction::JoinInvite {
                invite: "INVITE".to_string()
            }
        );
        assert_eq!(
            pair_action(false, None, Some("REPLY".to_string()), false, false).unwrap(),
            PairAction::SubmitReply {
                reply: "REPLY".to_string()
            }
        );
        assert_eq!(
            pair_action(false, None, None, true, false).unwrap(),
            PairAction::Confirm { accept: true }
        );
        assert_eq!(
            pair_action(false, None, None, false, true).unwrap(),
            PairAction::Confirm { accept: false }
        );
    }

    #[test]
    fn peer_targets_are_free_text_resolved_at_runtime() {
        // Ticket 041: a target may be an IP or a local name, so clap no longer
        // rejects non-IP text. Resolution happens against the live snapshot
        // when the command reaches the engine.
        assert!(parse(&["p2p-net", "pair", "not-an-ip", "--create"]).is_ok());
        assert!(parse(&["p2p-net", "disconnect", "老王"]).is_ok());
    }

    #[test]
    fn status_subcommand_parses_human_and_json() {
        assert!(matches!(
            parse(&["p2p-net", "status"]).unwrap().command,
            Some(Commands::Status { json: false })
        ));
        assert!(matches!(
            parse(&["p2p-net", "status", "--json"]).unwrap().command,
            Some(Commands::Status { json: true })
        ));
    }

    #[test]
    fn peers_subcommand_parses_list_and_rename() {
        assert!(matches!(
            parse(&["p2p-net", "peers"]).unwrap().command,
            Some(Commands::Peers { action: None })
        ));
        match parse(&["p2p-net", "peers", "rename", "10.77.0.2", "老王"])
            .unwrap()
            .command
        {
            Some(Commands::Peers {
                action:
                    Some(PeersCommands::Rename {
                        target,
                        label,
                        clear,
                    }),
            }) => {
                assert_eq!(target, "10.77.0.2");
                assert_eq!(label.as_deref(), Some("老王"));
                assert!(!clear);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&["p2p-net", "peers", "rename", "老王", "--clear"])
            .unwrap()
            .command
        {
            Some(Commands::Peers {
                action:
                    Some(PeersCommands::Rename {
                        target,
                        label,
                        clear,
                    }),
            }) => {
                assert_eq!(target, "老王");
                assert_eq!(label, None);
                assert!(clear);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        // A rename needs exactly one of a new name or --clear.
        assert!(parse(&["p2p-net", "peers", "rename", "老王"]).is_err());
        assert!(parse(&["p2p-net", "peers", "rename", "老王", "老李", "--clear"]).is_err());

        let mut command = Cli::command();
        let peers_help = command
            .find_subcommand_mut("peers")
            .expect("peers subcommand")
            .render_help()
            .to_string();
        assert!(peers_help.contains("rename"), "{peers_help}");
        assert!(peers_help.contains("仅本机"), "{peers_help}");
    }

    #[test]
    fn disconnect_requires_one_target() {
        assert!(parse(&["p2p-net", "disconnect"]).is_err());
        assert!(parse(&["p2p-net", "disconnect", "10.77.0.2", "--all"]).is_err());

        match parse(&["p2p-net", "disconnect", "10.77.0.2"])
            .unwrap()
            .command
        {
            Some(Commands::Disconnect { peer, all }) => {
                assert_eq!(peer.as_deref(), Some("10.77.0.2"));
                assert!(!all);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&["p2p-net", "disconnect", "--all"]).unwrap().command {
            Some(Commands::Disconnect { peer, all }) => {
                assert_eq!(peer, None);
                assert!(all);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn config_subcommands_parse() {
        assert!(matches!(
            parse(&["p2p-net", "config", "init"]).unwrap().command,
            Some(Commands::Config {
                action: ConfigCommands::Init { address: None }
            })
        ));
        assert!(matches!(
            parse(&["p2p-net", "config", "init", "--address", "10.77.0.3"])
                .unwrap()
                .command,
            Some(Commands::Config {
                action: ConfigCommands::Init { address: Some(addr) }
            }) if addr.to_string() == "10.77.0.3"
        ));
        assert!(matches!(
            parse(&["p2p-net", "config", "set-address", "10.77.0.4"])
                .unwrap()
                .command,
            Some(Commands::Config {
                action: ConfigCommands::SetAddress { address }
            }) if address.to_string() == "10.77.0.4"
        ));
        assert!(matches!(
            parse(&["p2p-net", "config", "path"]).unwrap().command,
            Some(Commands::Config {
                action: ConfigCommands::Path
            })
        ));
        assert!(matches!(
            parse(&["p2p-net", "config", "show"]).unwrap().command,
            Some(Commands::Config {
                action: ConfigCommands::Show
            })
        ));
        match parse(&["p2p-net", "config", "check", "--config", "/tmp/c.toml"]).unwrap() {
            Cli {
                config: Some(config),
                command:
                    Some(Commands::Config {
                        action: ConfigCommands::Check,
                    }),
            } => assert_eq!(config, PathBuf::from("/tmp/c.toml")),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn global_config_parses_before_and_after_the_subcommand() {
        match parse(&[
            "p2p-net",
            "--config",
            "/data/p2p/config.toml",
            "config",
            "path",
        ])
        .unwrap()
        {
            Cli {
                config: Some(config),
                command:
                    Some(Commands::Config {
                        action: ConfigCommands::Path,
                    }),
            } => assert_eq!(config, PathBuf::from("/data/p2p/config.toml")),
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&[
            "p2p-net",
            "config",
            "init",
            "--config",
            "/data/p2p/config.toml",
        ])
        .unwrap()
        {
            Cli {
                config: Some(config),
                command:
                    Some(Commands::Config {
                        action: ConfigCommands::Init { address: None },
                    }),
            } => assert_eq!(config, PathBuf::from("/data/p2p/config.toml")),
            other => panic!("unexpected command: {other:?}"),
        }
        let cli = parse(&["p2p-net", "--config", "/data/p2p/config.toml"]).unwrap();
        assert!(cli.command.is_none());
        assert_eq!(cli.config, Some(PathBuf::from("/data/p2p/config.toml")));
    }

    #[test]
    fn reserve_subcommands_parse() {
        assert!(matches!(
            parse(&["p2p-net", "reserve"]).unwrap().command,
            Some(Commands::Reserve { action: None })
        ));
        assert!(matches!(
            parse(&["p2p-net", "reserve", "new"]).unwrap().command,
            Some(Commands::Reserve {
                action: Some(ReserveCommands::New)
            })
        ));
        assert!(matches!(
            parse(&["p2p-net", "reserve", "list"]).unwrap().command,
            Some(Commands::Reserve {
                action: Some(ReserveCommands::List)
            })
        ));
        match parse(&["p2p-net", "reserve", "ack", "p2pack1:AbCdEf"])
            .unwrap()
            .command
        {
            Some(Commands::Reserve {
                action: Some(ReserveCommands::Ack { receipt }),
            }) => assert_eq!(
                receipt.as_deref(),
                Some("p2pack1:AbCdEf"),
                "inline receipts keep their original case"
            ),
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(matches!(
            parse(&["p2p-net", "reserve", "ack"]).unwrap().command,
            Some(Commands::Reserve {
                action: Some(ReserveCommands::Ack { receipt: None })
            })
        ));
        match parse(&["p2p-net", "reserve", "cancel", "10.77.0.3"])
            .unwrap()
            .command
        {
            Some(Commands::Reserve {
                action: Some(ReserveCommands::Cancel { peer }),
            }) => assert_eq!(peer.to_string(), "10.77.0.3"),
            other => panic!("unexpected command: {other:?}"),
        }
        match parse(&[
            "p2p-net",
            "reserve",
            "forget",
            "10.77.0.1",
            "10.77.0.3",
            "--yes",
        ])
        .unwrap()
        .command
        {
            Some(Commands::Reserve {
                action: Some(ReserveCommands::Forget { inviter, peer, yes }),
            }) => {
                assert_eq!(inviter.to_string(), "10.77.0.1");
                assert_eq!(peer.to_string(), "10.77.0.3");
                assert!(yes);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn reserve_help_lists_every_form() {
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("reserve")
            .expect("reserve subcommand")
            .render_help()
            .to_string();
        for needle in ["new", "list", "ack", "cancel", "forget"] {
            assert!(
                help.contains(needle),
                "reserve help missing {needle:?}: {help}"
            );
        }
    }

    #[test]
    fn doctor_subcommand_parses() {
        assert!(matches!(
            parse(&["p2p-net", "doctor"]).unwrap().command,
            Some(Commands::Doctor)
        ));
    }

    #[test]
    fn run_accepts_verbose() {
        match parse(&["p2p-net", "run", "--verbose", "--dry-run"])
            .unwrap()
            .command
        {
            Some(Commands::Run {
                verbose, dry_run, ..
            }) => {
                assert!(verbose);
                assert!(dry_run);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
}

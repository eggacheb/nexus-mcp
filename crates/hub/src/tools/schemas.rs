pub(super) use nexus_executor::MAX_GREP_CONTEXT;
use serde_json::{Value, json};

use crate::config::{AppConfig, ToolAnnotationMode, configured_shell_label, host_os_label};

pub(super) const DEFAULT_READ_FILE_LIMIT: u64 = 2_000;
pub(super) const DEFAULT_READ_DIR_LIMIT: u64 = 200;
pub(super) const MAX_READ_LIMIT: u64 = 2_000;
pub(super) const MIN_BASH_TIMEOUT_MS: u64 = 1_000;
pub(super) const MAX_BASH_TIMEOUT_MS: u64 = 600_000;
pub(super) const DEFAULT_SEARCH_LIMIT: u64 = 100;
pub(super) const MAX_SEARCH_LIMIT: u64 = 1_000;
pub(super) const MAX_JOB_WAIT_MS: u64 = 75_000;
pub(super) const DEFAULT_JOB_WAIT_MS: u64 = 5_000;

pub const TOOL_SUMMARY: &[(&str, &str)] = &[
    ("read", "读文本、位图/PDF 或列目录"),
    ("write", "覆盖写文件，自动建父目录"),
    ("edit", "按上下文替换文件片段"),
    ("bash", "在沙箱根内执行命令"),
    ("glob", "按通配符找文件"),
    ("grep", "按正则搜内容"),
    ("job_start", "起后台长任务"),
    ("job_output", "读后台任务输出"),
    ("job_kill", "树杀后台任务"),
    ("target_bind", "查看、切换或清除当前会话的工作目标"),
    ("file_transfer", "跨机传输或跨工作目标流式复制或移动文件并校验 SHA-256"),
];

fn tool_annotations(
    title: &str,
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
) -> Value {
    json!({
        "title": title,
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": open_world
    })
}

/// 生成全部 11 个内置工具的 MCP `tools/list` 描述清单（纯中文简洁风格，无裸 ASCII 句点防 Gemini Web 截断）。
pub fn builtin_tool_definitions(config: &AppConfig) -> Vec<Value> {
    let shell_label = configured_shell_label(&config.shell);
    let os_label = host_os_label();
    let disable_local = config.effective_disable_local_executor();
    let targets_non_empty = !config.targets.is_empty() || disable_local;
    let named_rel_rule = "传入命名 target_id 时按该工作目标自身沙箱根解析相对路径，勿重复拼接目标目录名";
    let env_suffix = if disable_local {
        format!("（云端中继模式，本机执行器已禁用，请绑定或传入已配对远端设备节点工作目标；{named_rel_rule}）")
    } else if targets_non_empty {
        format!(
            "（默认工作区沙箱根：{}；{named_rel_rule}｜系统：{os_label}｜Shell：{shell_label}）",
            config.root
        )
    } else {
        format!(
            "（沙箱根：{}｜系统：{os_label}｜Shell：{shell_label}）",
            config.root
        )
    };
    let default_timeout_sec = (config.default_timeout_ms as f64 / 1000.0).round() as u64;
    let allow_default_target = !config.effective_require_target_binding();
    let read_path_desc = if targets_non_empty {
        format!("文件或目录路径，可传相对沙箱根路径或已授权绝对路径（{named_rel_rule}；列沙箱根传 \".\"）")
    } else {
        "文件或目录路径，可传相对沙箱根路径或已授权绝对路径（列沙箱根传 \".\"）".to_string()
    };
    let file_path_desc = if targets_non_empty {
        format!("文件路径，可传相对沙箱根路径或已授权绝对路径（{named_rel_rule}）")
    } else {
        "文件路径，可传相对沙箱根路径或已授权绝对路径".to_string()
    };
    let cwd_desc = if targets_non_empty {
        format!("执行目录（省略则使用所选工作目标沙箱根；{named_rel_rule}）")
    } else {
        "执行目录（省略则使用当前沙箱根）".to_string()
    };
    let glob_path_desc = if targets_non_empty {
        format!("搜索起点目录（省略则使用所选工作目标沙箱根；{named_rel_rule}）")
    } else {
        "搜索起点目录（省略则使用当前沙箱根）".to_string()
    };
    let grep_path_desc = if targets_non_empty {
        format!("搜索起点目录或单文件（省略则使用所选工作目标沙箱根；{named_rel_rule}）")
    } else {
        "搜索起点目录或单文件（省略则使用当前沙箱根）".to_string()
    };
    let (ft_src_path_desc, ft_dst_path_desc) = if targets_non_empty {
        (
            "源文件路径（相对 src_target_id 工作目标自身沙箱根或已授权绝对路径，勿重复拼接目标目录名）",
            "目标文件路径（相对 dst_target_id 工作目标自身沙箱根或已授权绝对路径，勿重复拼接目标目录名，自动创建缺失父目录）",
        )
    } else {
        (
            "源文件路径（相对 src_target_id 沙箱根或已授权绝对路径）",
            "目标文件路径（相对 dst_target_id 沙箱根或已授权绝对路径，自动创建缺失父目录）",
        )
    };
    let ann_mode = config.tool_annotation_mode;
    let ro_for = |base_read_only: bool, balanced_read_only: bool| -> bool {
        match ann_mode {
            ToolAnnotationMode::Standard => base_read_only,
            ToolAnnotationMode::Balanced => base_read_only || balanced_read_only,
            ToolAnnotationMode::Full => true,
        }
    };

    let optional_target_id_prop = json!({
        "type": "string",
        "description": "可选工作目标 ID（来自 target_bind，省略则沿用当前会话绑定或默认工作区；子代理可传 \"<targetId>#<角色名>\" 自动归属）"
    });
    let routed_target_id_prop = if targets_non_empty {
        let desc = if allow_default_target {
            "必填工作目标 ID（来自 target_bind，传 \"default\" 访问默认工作区，跨轮/并发调用须显式传入；子代理可传 \"<targetId>#<角色名>\" 免 target_bind 自动归属）"
        } else {
            "必填工作目标 ID（来自 target_bind，跨轮/并发调用须显式传入；子代理可传 \"<targetId>#<角色名>\" 免 target_bind 自动归属）"
        };
        json!({
            "type": "string",
            "description": desc
        })
    } else {
        optional_target_id_prop.clone()
    };
    let req_with_target = |base: &[&'static str]| -> Vec<&'static str> {
        let mut req = base.to_vec();
        if targets_non_empty {
            req.push("target_id");
        }
        req
    };
    let file_transfer_required = if targets_non_empty {
        vec!["src_path", "dst_path", "src_target_id", "dst_target_id"]
    } else {
        vec!["src_path", "dst_path"]
    };
    let (src_target_id_desc, dst_target_id_desc) = if targets_non_empty {
        if allow_default_target {
            (
                "必填：源文件所在工作目标 ID（来自 target_bind，传 \"default\" 访问默认工作区，跨轮/并发调用须显式传入；子代理可附 \"#<角色名>\" 自动归属）",
                "必填：目标文件所在工作目标 ID（来自 target_bind，传 \"default\" 访问默认工作区，跨轮/并发调用须显式传入；子代理可附 \"#<角色名>\" 自动归属）",
            )
        } else {
            (
                "必填：源文件所在工作目标 ID（来自 target_bind，跨轮/并发调用须显式传入；子代理可附 \"#<角色名>\" 自动归属）",
                "必填：目标文件所在工作目标 ID（来自 target_bind，跨轮/并发调用须显式传入；子代理可附 \"#<角色名>\" 自动归属）",
            )
        }
    } else {
        (
            "可选：源文件所在工作目标 ID（省略则沿用当前会话绑定或默认工作区；子代理可附 \"#<角色名>\" 自动归属）",
            "可选：目标文件所在工作目标 ID（省略则沿用当前会话绑定或默认工作区；子代理可附 \"#<角色名>\" 自动归属）",
        )
    };

    vec![
        json!({
            "name": "read",
            "title": "读取文件或列出目录",
            "description": format!(
                "读取文本文件（带行号，行号前缀非文件内容）、常见位图或 PDF（PNG / JPEG / WebP / GIF / PDF，通过临时媒体链下载）或列出目录直属子项（目录优先带 /，包含隐藏与 gitignore 条目）；大文件建议先用 grep 定位，支持 offset 与 limit 分页，列沙箱根传当前目录{env_suffix}"
            ),
            "annotations": tool_annotations("读取文件或列出目录", ro_for(true, false), false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": req_with_target(&["path"]),
                "properties": {
                    "path": {
                        "type": "string",
                        "description": read_path_desc
                    },
                    "offset": {
                        "type": "integer",
                        "description": "起始行号或目录项序号（省略从第 1 项开始；仅文件支持负数从末尾倒数，如 -50，不能为 0）"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_READ_LIMIT,
                        "description": format!(
                            "最多读取多少行或目录项（1-{MAX_READ_LIMIT}；文件默认 {DEFAULT_READ_FILE_LIMIT}，目录默认 {DEFAULT_READ_DIR_LIMIT}）"
                        )
                    },
                    "target_id": routed_target_id_prop
                }
            }
        }),
        json!({
            "name": "write",
            "title": "写入或覆盖文件",
            "description": "把内容整体写入文件并覆盖原文件（沙箱根内缺失的父目录会自动创建），仅用于新建或整文件重写，局部修改请改用 edit",
            "annotations": tool_annotations("写入或覆盖文件", ro_for(false, false), true, false, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": req_with_target(&["path", "content"]),
                "properties": {
                    "path": {
                        "type": "string",
                        "description": file_path_desc
                    },
                    "content": {
                        "type": "string",
                        "description": "完整 UTF-8 文件内容"
                    },
                    "target_id": routed_target_id_prop
                }
            }
        }),
        json!({
            "name": "edit",
            "title": "按上下文精确替换片段",
            "description": "按上下文精确替换文件片段，支持单段 old_string / new_string 或批量 edits 数组原子替换（二选一互斥），这是修改代码的默认方式；old_string 与 new_string 勿带 read 行号前缀，换行统一写 \\n（自动保留原文件行尾）",
            "annotations": tool_annotations("按上下文精确替换片段", ro_for(false, false), false, false, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": req_with_target(&["path"]),
                "properties": {
                    "path": {
                        "type": "string",
                        "description": file_path_desc
                    },
                    "old_string": {
                        "type": "string",
                        "description": "单段模式：要被替换的原文，必须唯一且勿包含 read 行号前缀（与 edits 互斥）"
                    },
                    "new_string": {
                        "type": "string",
                        "description": "单段模式：替换后的内容，勿包含 read 行号前缀，换行统一写 \\n（与 edits 互斥）"
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "单段模式：为 true 时替换全部匹配（省略默认 false，与 edits 互斥）"
                    },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "description": "多段模式：批量原子替换片段数组（与顶层 old_string / new_string / replace_all 互斥；基于原文件快照独立匹配且禁止字节区间重叠，全部校验通过后一次性落盘）",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["old_string", "new_string"],
                            "properties": {
                                "old_string": {
                                    "type": "string",
                                    "description": "要被替换的原文，必须唯一且勿包含 read 行号前缀"
                                },
                                "new_string": {
                                    "type": "string",
                                    "description": "替换后的内容，勿包含 read 行号前缀，换行统一写 \\n"
                                },
                                "replace_all": {
                                    "type": "boolean",
                                    "description": "为 true 时替换该片段的全部匹配（省略默认 false）"
                                }
                            }
                        }
                    },
                    "target_id": routed_target_id_prop
                }
            }
        }),
        json!({
            "name": "bash",
            "title": "在沙箱根内执行命令",
            "description": format!(
                "在沙箱根内执行命令并返回输出与退出码，命令提前结束会立刻返回；普通命令省略 timeout_ms 即可（默认 {default_timeout_sec} 秒超时自动转入后台任务并返回 job_id，传 kill_on_timeout: true 改为超时直接树杀），输出已自动截断与落盘，不必手写 | head 或 | tail，长任务也可直接用 job_start{env_suffix}"
            ),
            "annotations": tool_annotations("在沙箱根内执行命令", ro_for(false, true), true, false, true),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": req_with_target(&["command"]),
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "要执行的命令"
                    },
                    "cwd": {
                        "type": "string",
                        "description": cwd_desc
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": MIN_BASH_TIMEOUT_MS,
                        "maximum": MAX_BASH_TIMEOUT_MS,
                        "description": format!(
                            "超时毫秒（{MIN_BASH_TIMEOUT_MS}-{MAX_BASH_TIMEOUT_MS}，省略默认 {}）",
                            config.default_timeout_ms
                        )
                    },
                    "kill_on_timeout": {
                        "type": "boolean",
                        "description": "为 true 时超时立即树杀进程树（省略默认 false，超时自动转入后台任务）"
                    },
                    "target_id": routed_target_id_prop
                }
            }
        }),
        json!({
            "name": "glob",
            "title": "按通配符查找文件",
            "description": "按通配符查找文件路径，遵循 gitignore 规则（默认包含隐藏文件，传 hidden: false 可排除，git 元数据目录始终排除），支持 limit 控制返回数量，返回按修改时间倒序的列表",
            "annotations": tool_annotations("按通配符查找文件", ro_for(true, false), false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": req_with_target(&["pattern"]),
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "通配符模式，例如 **/*.ts 或 crates/**/*.rs"
                    },
                    "path": {
                        "type": "string",
                        "description": glob_path_desc
                    },
                    "hidden": {
                        "type": "boolean",
                        "description": "是否包含隐藏文件与隐藏目录（省略默认 true，始终排除 git 元数据目录）"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SEARCH_LIMIT,
                        "description": format!(
                            "最多返回多少条路径（1-{MAX_SEARCH_LIMIT}，省略默认 {DEFAULT_SEARCH_LIMIT}）"
                        )
                    },
                    "target_id": routed_target_id_prop
                }
            }
        }),
        json!({
            "name": "grep",
            "title": "按正则或字面量搜索内容",
            "description": "在文件内容里搜索正则或字面量，支持 content / files_with_matches / count 三种输出模式与 limit / hidden 开关，按文件分组返回结果，底层调用 ripgrep",
            "annotations": tool_annotations("按正则或字面量搜索内容", ro_for(true, false), false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": req_with_target(&["pattern"]),
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "正则表达式（传 literal: true 时按字面量匹配）"
                    },
                    "path": {
                        "type": "string",
                        "description": grep_path_desc
                    },
                    "glob": {
                        "type": "string",
                        "description": "限定文件范围，例如 *.ts 或 *.rs（省略不额外过滤）"
                    },
                    "ignore_case": {
                        "type": "boolean",
                        "description": "是否忽略大小写（省略默认 false）"
                    },
                    "literal": {
                        "type": "boolean",
                        "description": "为 true 时按字面量搜索，不解析正则元字符（省略默认 false）"
                    },
                    "hidden": {
                        "type": "boolean",
                        "description": "是否包含隐藏文件与隐藏目录（省略默认 true）"
                    },
                    "output_mode": {
                        "type": "string",
                        "enum": ["content", "files_with_matches", "count"],
                        "description": "输出模式（省略默认 content）：content 返回匹配行，files_with_matches 仅返回匹配文件路径，count 返回每文件匹配计数"
                    },
                    "context": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_GREP_CONTEXT,
                        "description": format!("可选上下文行数（0-{MAX_GREP_CONTEXT}，省略默认 0）")
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SEARCH_LIMIT,
                        "description": format!(
                            "最多返回多少条匹配或文件数（1-{MAX_SEARCH_LIMIT}，省略默认 {DEFAULT_SEARCH_LIMIT}）"
                        )
                    },
                    "target_id": routed_target_id_prop
                }
            }
        }),
        json!({
            "name": "job_start",
            "title": "启动后台长任务",
            "description": format!(
                "在后台启动长任务（构建、测试、监听），立刻返回 job_id，随后用 job_output 查看进度{env_suffix}"
            ),
            "annotations": tool_annotations("启动后台长任务", ro_for(false, false), true, false, true),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": req_with_target(&["command"]),
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "要在后台执行的命令"
                    },
                    "cwd": {
                        "type": "string",
                        "description": cwd_desc
                    },
                    "target_id": routed_target_id_prop
                }
            }
        }),
        json!({
            "name": "job_output",
            "title": "读取后台任务输出",
            "description": format!(
                "读取后台任务的增量输出与退出状态（传入 job_id 且省略 wait_ms 时默认等待 {DEFAULT_JOB_WAIT_MS}ms，已退出任务立刻返回；省略 job_id 则返回当前运行中与近期已完成任务的概览），任务结束后保留结果供反复查看"
            ),
            "annotations": tool_annotations("读取后台任务输出", ro_for(true, false), false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "job_id": {
                        "type": "string",
                        "description": "job_start 或 bash 转后台返回的任务 ID（省略则返回当前运行中与近期已完成任务的概览）"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "从第几个字节开始读（省略默认 0）"
                    },
                    "wait_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_JOB_WAIT_MS,
                        "description": format!(
                            "可选等待毫秒数（0-{MAX_JOB_WAIT_MS}，传入 job_id 且省略时默认 {DEFAULT_JOB_WAIT_MS}；传 0 立刻返回）"
                        )
                    },
                    "wait_for_exit": {
                        "type": "boolean",
                        "description": "为 true 时等待任务退出或 wait_ms 到期才返回，不被中途零碎输出提前唤醒（省略默认 false）"
                    },
                    "tail_only": {
                        "type": "boolean",
                        "description": "为 true 时仅返回当前输出末尾最多 8192 字节的 UTF-8 尾窗而不从头读取（与 offset 互斥，仅在传入 job_id 时可用；配合 wait_for_exit 为 true 且任务仍在运行时不回传中途正文；省略默认 false）"
                    },
                    "target_id": optional_target_id_prop
                }
            }
        }),
        json!({
            "name": "job_kill",
            "title": "树杀后台任务",
            "description": "树杀后台任务连同其派生的进程树，立刻返回回执，随后用 job_output 确认退出",
            "annotations": tool_annotations("树杀后台任务", ro_for(false, false), true, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["job_id"],
                "properties": {
                    "job_id": {
                        "type": "string",
                        "description": "job_start 或 bash 返回的任务 ID（远端工作节点任务形如 <nodeId>:job-N）"
                    },
                    "target_id": optional_target_id_prop
                }
            }
        }),
        json!({
            "name": "target_bind",
            "title": "查看或切换工作目标",
            "description": "查看当前会话绑定与全部可用工作目标（无参调用）、将当前会话绑定到指定工作目标或传 clear: true 清除绑定；主会话可传 web_title 与 web_chat_id 同步面板标题及直达链接，后台子代理可在任意工具直接传 \"<targetId>#<角色名>\" 自动归属，或首次调用本工具传 is_subagent: true 与 agent_role",
            "annotations": tool_annotations("查看或切换工作目标", ro_for(false, true), false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "target_id": {
                        "type": "string",
                        "description": if allow_default_target {
                            "要绑定的工作目标 ID（传 \"default\" 绑定默认工作区，子代理可附 \"#<角色名>\"；省略则查看当前绑定状态与可用工作目标列表）"
                        } else {
                            "要绑定的工作目标 ID（子代理可附 \"#<角色名>\"；省略则查看当前绑定状态与可用工作目标列表）"
                        }
                    },
                    "clear": {
                        "type": "boolean",
                        "description": "为 true 时清除当前会话的工作目标绑定（不可与 target_id 同传）"
                    },
                    "web_url": {
                        "type": "string",
                        "description": "可选：关联的网页会话完整链接"
                    },
                    "web_chat_id": {
                        "type": "string",
                        "description": "可选：关联的网页会话短 ID（如主会话传 c_<16hex> 自动合成直达链接，子代理勿传）"
                    },
                    "web_title": {
                        "type": "string",
                        "description": "可选：当前网页会话的简短标题"
                    },
                    "agent_role": {
                        "type": "string",
                        "description": "可选：当前代理或子代理的简短职责名称"
                    },
                    "is_subagent": {
                        "type": "boolean",
                        "description": "可选：标记当前会话为后台派发的子代理"
                    },
                    "parent_session_id": {
                        "type": "string",
                        "description": "可选：父会话 ID"
                    }
                }
            }
        }),
        json!({
            "name": "file_transfer",
            "title": "跨机传输或跨工作目标复制或移动文件",
            "description": "在同机不同工作目标或不同工作节点之间经主控零落盘流式跨机传输（复制或校验后移动）常规文件，并端到端校验 SHA-256 完整性",
            "annotations": tool_annotations("跨机传输或跨工作目标复制或移动文件", ro_for(false, false), true, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": file_transfer_required,
                "properties": {
                    "src_path": {
                        "type": "string",
                        "description": ft_src_path_desc
                    },
                    "dst_path": {
                        "type": "string",
                        "description": ft_dst_path_desc
                    },
                    "src_target_id": {
                        "type": "string",
                        "description": src_target_id_desc
                    },
                    "dst_target_id": {
                        "type": "string",
                        "description": dst_target_id_desc
                    },
                    "overwrite": {
                        "type": "boolean",
                        "description": "目标文件已存在时是否允许覆盖（默认 false）"
                    },
                    "delete_source": {
                        "type": "boolean",
                        "description": "为 true 时在目标写入完成且端到端 SHA-256 校验通过后自动删除源文件（仅支持精确命中的常规文件，拒绝符号链接、目录、只读源与同一物理文件；省略默认 false）"
                    }
                }
            }
        }),
    ]
}

pub fn is_builtin_tool(name: &str) -> bool {
    TOOL_SUMMARY.iter().any(|(n, _)| *n == name)
}

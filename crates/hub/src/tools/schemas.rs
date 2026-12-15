use serde_json::{Value, json};

use crate::config::{AppConfig, configured_shell_label, host_os_label};

pub(super) const DEFAULT_READ_FILE_LIMIT: u64 = 2_000;
pub(super) const DEFAULT_READ_DIR_LIMIT: u64 = 200;
pub(super) const MAX_READ_LIMIT: u64 = 2_000;
pub(super) const MIN_BASH_TIMEOUT_MS: u64 = 1_000;
pub(super) const MAX_BASH_TIMEOUT_MS: u64 = 600_000;
pub(super) const MAX_GREP_CONTEXT: u64 = 10;
pub(super) const DEFAULT_SEARCH_LIMIT: u64 = 100;
pub(super) const MAX_SEARCH_LIMIT: u64 = 1_000;
pub(super) const MAX_JOB_WAIT_MS: u64 = 30_000;
pub(super) const DEFAULT_JOB_WAIT_MS: u64 = 5_000;

pub const TOOL_SUMMARY: &[(&str, &str)] = &[
    ("read", "读文本、位图/PDF 或列目录"),
    ("write", "覆盖写文件，自动建父目录"),
    ("edit", "按上下文替换文件片段"),
    ("bash", "在沙箱里跑命令"),
    ("glob", "按通配符找文件"),
    ("grep", "按正则搜内容"),
    ("job_start", "起后台长任务"),
    ("job_output", "读后台任务输出"),
    ("job_kill", "结束后台任务"),
    ("target_bind", "查看、切换或清除当前会话的工作目标"),
    ("file_transfer", "跨节点或跨项目流式复制文件并校验 SHA-256"),
];

/// 生成全部 11 个内置工具的 MCP `tools/list` 描述清单。
pub fn builtin_tool_definitions(config: &AppConfig) -> Vec<Value> {
    let shell_label = configured_shell_label(&config.shell);
    let os_label = host_os_label();
    let env_suffix = format!("（沙箱根：{}｜系统：{os_label}｜Shell：{shell_label}）", config.root);
    let default_timeout_sec = (config.default_timeout_ms as f64 / 1000.0).round() as u64;

    let read_only_ann = json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let write_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": false
    });
    let edit_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
    });
    let exec_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": true
    });
    let kill_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let bind_ann = json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    });
    let target_id_prop = json!({
        "type": "string",
        "description": "可选工作目标 ID（临时覆盖当前会话绑定，省略则沿用会话绑定或默认沙箱根）"
    });

    vec![
        json!({
            "name": "read",
            "title": "Read file or directory",
            "description": format!("读取文本文件（带行号，行号前缀非文件内容）、常见位图或 PDF（PNG / JPEG / WebP / GIF / PDF，通过临时媒体链下载）或列出目录直属子项（目录优先带 /，包含隐藏与 gitignore 条目）；大文件建议先用 grep 定位，支持 offset 与 limit 分页，列沙箱根传当前目录{env_suffix}。"),
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "文件或目录路径，可传相对沙箱根路径或绝对路径（列沙箱根传 \".\"）" },
                    "offset": { "type": "integer", "description": "起始行号或目录项序号（省略则从第 1 项开始；仅文件支持负数从末尾倒数，如 -50）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_READ_LIMIT, "description": format!("最多读取多少行或目录项（省略则文件默认 {DEFAULT_READ_FILE_LIMIT}、目录默认 {DEFAULT_READ_DIR_LIMIT}，上限 {MAX_READ_LIMIT}）") },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "write",
            "title": "Write file",
            "description": "把内容整体写入文件并覆盖原文件（沙箱内缺失的父目录会自动创建），仅用于新建或整文件重写，局部修改请改用 edit。",
            "annotations": write_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string", "description": "文件路径，可传相对沙箱根路径或绝对路径" },
                    "content": { "type": "string", "description": "完整文件内容" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "edit",
            "title": "Edit file",
            "description": "按上下文精确替换文件片段，old_string 必须在文件内唯一（否则失败并返回 isError: true），这是修改代码的默认方式；old_string 与 new_string 勿带 read 行号前缀，换行统一写 \\n（自动保留原文件行尾）。",
            "annotations": edit_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "old_string", "new_string"],
                "properties": {
                    "path": { "type": "string", "description": "文件路径，可传相对沙箱根路径或绝对路径" },
                    "old_string": { "type": "string", "description": "要被替换的原文，必须唯一且勿包含 read 行号前缀" },
                    "new_string": { "type": "string", "description": "替换后的内容，勿包含 read 行号前缀，换行统一写 \\n" },
                    "replace_all": { "type": "boolean", "description": "为 true 时替换全部匹配（省略则默认 false，仅允许唯一匹配）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "bash",
            "title": "Run command",
            "description": format!("在沙箱内执行命令并返回输出与退出码，命令提前结束会立刻返回；普通命令省略 timeout_ms 即可（默认 {default_timeout_sec} 秒超时自动转入后台任务并返回 job_id，传 kill_on_timeout: true 改为超时直接终止），输出已自动截断与落盘，不必手写 | head 或 | tail，长任务也可直接用 job_start{env_suffix}。"),
            "annotations": exec_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": { "type": "string", "description": "要执行的命令" },
                    "cwd": { "type": "string", "description": "执行目录（省略则默认沙箱根）" },
                    "timeout_ms": { "type": "integer", "minimum": MIN_BASH_TIMEOUT_MS, "maximum": MAX_BASH_TIMEOUT_MS, "description": format!("超时毫秒（{MIN_BASH_TIMEOUT_MS}-{MAX_BASH_TIMEOUT_MS}，省略则默认 {}）", config.default_timeout_ms) },
                    "kill_on_timeout": { "type": "boolean", "description": "为 true 时超时立即终止进程树（省略则默认 false，超时自动转入后台任务）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "glob",
            "title": "Find files",
            "description": "按通配符查找文件路径，遵循 gitignore 规则（默认包含隐藏文件，传 hidden: false 可排除，git 元数据目录始终排除），支持 limit 控制返回数量，返回按修改时间倒序的列表。",
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "description": "通配符，例如 **/*.ts" },
                    "path": { "type": "string", "description": "搜索起点目录（省略则默认沙箱根）" },
                    "hidden": { "type": "boolean", "description": "是否包含隐藏文件与隐藏目录（省略则默认 true，.git 始终排除）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "description": format!("最多返回多少条路径（1-{MAX_SEARCH_LIMIT}，省略则默认 {DEFAULT_SEARCH_LIMIT}）") },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "grep",
            "title": "Search content",
            "description": "在文件内容里搜索正则或字面量，支持 content / files_with_matches / count 三种输出模式与 limit / hidden 开关，按文件分组返回结果，底层调用 ripgrep。",
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "description": "正则表达式（传 literal: true 时按字面量匹配）" },
                    "path": { "type": "string", "description": "搜索起点目录或单文件（省略则默认沙箱根）" },
                    "glob": { "type": "string", "description": "限定文件范围，例如 *.ts（省略则不额外过滤）" },
                    "ignore_case": { "type": "boolean", "description": "是否忽略大小写（省略则默认 false）" },
                    "literal": { "type": "boolean", "description": "为 true 时按字面量搜索，不解析正则元字符（省略则默认 false）" },
                    "hidden": { "type": "boolean", "description": "是否包含隐藏文件与隐藏目录（省略则默认 true，.git 始终排除）" },
                    "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"], "description": "输出模式（省略则默认 content）：content 返回匹配行，files_with_matches 仅返回匹配文件路径，count 返回每文件匹配计数" },
                    "context": { "type": "integer", "minimum": 0, "maximum": MAX_GREP_CONTEXT, "description": format!("可选上下文行数（0-{MAX_GREP_CONTEXT}，省略则默认 0；上下文行用 line- 格式展示）") },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "description": format!("最多返回多少条匹配或文件数（1-{MAX_SEARCH_LIMIT}，省略则默认 {DEFAULT_SEARCH_LIMIT}）") },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_start",
            "title": "Start background job",
            "description": format!("在后台启动长任务（构建、测试、监听），立刻返回 job_id，随后用 job_output 查看进度{env_suffix}。"),
            "annotations": exec_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": { "type": "string", "description": "要执行的命令" },
                    "cwd": { "type": "string", "description": "执行目录（省略则默认沙箱根）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_output",
            "title": "Read job output",
            "description": format!("读取后台任务的增量输出与退出状态（传入 job_id 且省略 wait_ms 时默认等待 {DEFAULT_JOB_WAIT_MS}ms，已退出任务立刻返回；省略 job_id 则返回当前运行中与近期已完成任务的概览），任务结束后保留结果供反复查看。"),
            "annotations": read_only_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "job_id": { "type": "string", "description": "job_start 或 bash 转后台返回的任务 id（远端任务形如 <nodeId>:job-1；省略则返回当前运行中与近期已完成任务的概览）" },
                    "offset": { "type": "integer", "minimum": 0, "description": "从第几个字节开始读（省略则默认 0）" },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": MAX_JOB_WAIT_MS, "description": format!("可选短等待毫秒数（0-{MAX_JOB_WAIT_MS}，传入 job_id 且省略时默认 {DEFAULT_JOB_WAIT_MS}；显式传 0 立刻返回；任务退出或有新输出时提前返回）") },
                    "wait_for_exit": { "type": "boolean", "description": "为 true 时等待任务退出或 wait_ms 到期才返回，不被中途零碎输出提前唤醒（省略则默认 false）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_kill",
            "title": "Kill background job",
            "description": "终止后台任务连同其派生的进程树，立刻返回回执，随后用 job_output 确认退出。",
            "annotations": kill_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["job_id"],
                "properties": {
                    "job_id": { "type": "string", "description": "job_start 返回的任务 id（支持远端 <nodeId>:job-N）" },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "target_bind",
            "title": "Bind session target",
            "description": "查看、切换或清除当前会话绑定的工作目标；省略参数时返回当前绑定状态与全部可用目标，传 target_id 切换绑定，传 clear: true 清除绑定（若当前为宿主派发的子代理，可一并传入 is_subagent 与 agent_role 登记角色）。",
            "annotations": bind_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "target_id": { "type": "string", "description": "要绑定到当前会话的工作目标 ID（省略则查看当前绑定状态与可用目标列表）" },
                    "clear": { "type": "boolean", "description": "为 true 时清除当前会话的工作目标绑定" },
                    "web_url": { "type": "string", "description": "可选：关联到当前会话的网页对话完整链接" },
                    "web_chat_id": { "type": "string", "description": "可选：关联到当前会话的网页对话短 ID" },
                    "web_title": { "type": "string", "description": "可选：当前网页对话的简短标题" },
                    "agent_role": { "type": "string", "description": "可选：当前代理或子代理的简短职责名称（如 \"安全审查\"、\"前端构建\"），用于在工作台区分并发子代理" },
                    "is_subagent": { "type": "boolean", "description": "可选：当前连接是否为宿主派发的后台子代理（Subagent）" },
                    "parent_session_id": { "type": "string", "description": "可选：父主控会话 ID（若已知）" }
                }
            }
        }),
        json!({
            "name": "file_transfer",
            "title": "Stream transfer file across targets or nodes",
            "description": "在同机不同项目或不同设备节点之间直接流式传输文件（支持大文件与二进制产物，主控零磁盘落盘，不占 AI 上下文，端到端 SHA-256 完整性校验）。",
            "annotations": write_ann,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["src_path", "dst_path"],
                "properties": {
                    "src_path": { "type": "string", "description": "源文件路径（相对源工作目标根路径或绝对路径）" },
                    "dst_path": { "type": "string", "description": "目标文件路径（相对目标工作目标根路径或绝对路径，自动创建缺失父目录）" },
                    "src_target_id": { "type": "string", "description": "可选：源文件所在的工作目标 ID（省略则沿用当前会话绑定目标或默认沙箱根）" },
                    "dst_target_id": { "type": "string", "description": "可选：目标文件所在的工作目标 ID（省略则沿用当前会话绑定目标或默认沙箱根）" },
                    "overwrite": { "type": "boolean", "description": "目标文件已存在时是否允许覆盖（默认 false）" }
                }
            }
        }),
    ]
}

pub fn is_builtin_tool(name: &str) -> bool {
    TOOL_SUMMARY.iter().any(|(n, _)| *n == name)
}

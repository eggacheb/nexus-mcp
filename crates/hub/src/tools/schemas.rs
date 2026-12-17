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

/// 生成全部 11 个内置工具的 MCP `tools/list` 描述清单。
pub fn builtin_tool_definitions(config: &AppConfig) -> Vec<Value> {
    let shell_label = configured_shell_label(&config.shell);
    let os_label = host_os_label();
    let env_suffix = format!(
        " (Root: {} | OS: {os_label} | Shell: {shell_label}；沙箱根：{}｜系统：{os_label}｜Shell：{shell_label})",
        config.root, config.root
    );
    let default_timeout_sec = (config.default_timeout_ms as f64 / 1000.0).round() as u64;

    let target_id_prop = json!({
        "type": "string",
        "description": "Optional workspace target ID returned by target_bind; omit to use the session's bound target or default root. 可选工作目标 ID（来自 target_bind，省略则沿用会话绑定或默认沙箱根）"
    });

    vec![
        json!({
            "name": "read",
            "title": "Read file or list directory",
            "description": format!(
                "Read a UTF-8 text file (with 1-based line numbers), inspect an image/PDF via temporary media link, or list direct entries of a directory (pass \".\" for workspace root). Locate sections in large files with grep first and paginate using offset and limit.{env_suffix} 读取文本文件（带行号，行号前缀非文件内容）、位图/PDF 或列出目录直属子项。"
            ),
            "annotations": tool_annotations("Read file or list directory", true, false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative path from workspace root or authorized absolute path (pass \".\" to list workspace root). 文件或目录路径，可传相对沙箱根路径或绝对路径（列沙箱根传 \".\"）"
                    },
                    "offset": {
                        "type": "integer",
                        "description": "1-based start line or directory entry index; negative values count from end of file (e.g. -50). Cannot be 0. 起始行号或目录项序号（从 1 开始，文件支持负数从末尾倒数，不能为 0）"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_READ_LIMIT,
                        "description": format!(
                            "Max lines or entries to return (1-{MAX_READ_LIMIT}; defaults to {DEFAULT_READ_FILE_LIMIT} for files, {DEFAULT_READ_DIR_LIMIT} for directories). 最多读取行数或目录项数"
                        )
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "write",
            "title": "Create or overwrite file",
            "description": "Create a new file or overwrite an entire file with complete content (missing parent directories are created automatically). Use edit instead for partial modifications to existing files. 把内容整体写入文件并覆盖原文件（自动创建父目录），局部修改已有文件请改用 edit。",
            "annotations": tool_annotations("Create or overwrite file", false, true, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "content"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative or authorized absolute file path to write. 文件路径，可传相对沙箱根路径或绝对路径"
                    },
                    "content": {
                        "type": "string",
                        "description": "Complete UTF-8 file content to write. 完整文件内容"
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "edit",
            "title": "Edit file by exact snippet replacement",
            "description": "Replace an exact code or text snippet in an existing file. Read the target lines with read first; old_string must match uniquely unless replace_all is true, and must never include line-number prefixes from read. 按上下文精确替换文件片段（修改代码的默认方式），old_string 必须唯一且勿带 read 行号前缀，换行统一写 \\n。",
            "annotations": tool_annotations("Edit file by exact snippet replacement", false, true, false, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "old_string", "new_string"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative or authorized absolute file path to edit. 文件路径，可传相对沙箱根路径或绝对路径"
                    },
                    "old_string": {
                        "type": "string",
                        "description": "Exact existing text to replace (must be unique unless replace_all is true; exclude read line-number prefixes). 要被替换的原文，必须唯一且勿包含 read 行号前缀"
                    },
                    "new_string": {
                        "type": "string",
                        "description": "Replacement text using \\n newlines (original CRLF/LF line endings are preserved automatically). 替换后的内容，勿包含 read 行号前缀"
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "Set true to replace every occurrence of old_string in the file (default false). 为 true 时替换全部匹配（默认 false）"
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "bash",
            "title": "Run shell command in sandbox",
            "description": format!(
                "Execute a shell command inside the workspace sandbox and return stdout/stderr and exit code. Commands running longer than {default_timeout_sec}s automatically promote to a background job and return a job_id for job_output (unless kill_on_timeout is true); use job_start directly for long builds or watchers.{env_suffix} 在沙箱内执行命令并返回输出与退出码。"
            ),
            "annotations": tool_annotations("Run shell command in sandbox", false, true, false, true),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command string to execute (output is bounded automatically; avoid piping to head/tail). 要执行的命令"
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Working directory relative to workspace root or authorized absolute path (defaults to workspace root). 执行目录（省略则默认沙箱根）"
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": MIN_BASH_TIMEOUT_MS,
                        "maximum": MAX_BASH_TIMEOUT_MS,
                        "description": format!(
                            "Timeout in milliseconds ({MIN_BASH_TIMEOUT_MS}-{MAX_BASH_TIMEOUT_MS}; defaults to {}). 超时毫秒数",
                            config.default_timeout_ms
                        )
                    },
                    "kill_on_timeout": {
                        "type": "boolean",
                        "description": "If true, terminate the process tree on timeout instead of promoting to a background job (default false). 为 true 时超时立即终止进程树（默认 false，超时转入后台任务）"
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "glob",
            "title": "Find files by glob pattern",
            "description": "Find file paths matching a glob pattern (e.g. **/*.rs, src/**/*.tsx) sorted newest-modified first, respecting .gitignore rules (.git is always excluded). 按通配符查找文件路径，遵循 gitignore 规则并按修改时间倒序返回。",
            "annotations": tool_annotations("Find files by glob pattern", true, false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Glob pattern such as **/*.ts or crates/**/*.rs (use **/ prefix for recursive search). 通配符模式，如 **/*.ts"
                    },
                    "path": {
                        "type": "string",
                        "description": "Subdirectory to search from (defaults to workspace root). 搜索起点目录（省略则默认沙箱根）"
                    },
                    "hidden": {
                        "type": "boolean",
                        "description": "Include dotfiles and hidden directories (default true; .git is always excluded). 是否包含隐藏文件（默认 true）"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SEARCH_LIMIT,
                        "description": format!(
                            "Maximum matched paths to return (1-{MAX_SEARCH_LIMIT}; default {DEFAULT_SEARCH_LIMIT}). 最多返回条数"
                        )
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "grep",
            "title": "Search file contents with ripgrep",
            "description": "Search file contents using ripgrep regular expressions or literal strings, grouped by file with line numbers. Supports content, files_with_matches, and count output modes. 在文件内容里搜索正则或字面量（底层 ripgrep），按文件分组返回结果。",
            "annotations": tool_annotations("Search file contents with ripgrep", true, false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Regular expression pattern (or exact string when literal is true). 正则表达式（传 literal: true 时按字面量匹配）"
                    },
                    "path": {
                        "type": "string",
                        "description": "Directory or single file path to search (defaults to workspace root). 搜索起点目录或单文件"
                    },
                    "glob": {
                        "type": "string",
                        "description": "Optional file name filter glob such as *.rs or *.{ts,tsx}. 限定文件范围，例如 *.ts"
                    },
                    "ignore_case": {
                        "type": "boolean",
                        "description": "Case-insensitive matching when true (default false). 是否忽略大小写（默认 false）"
                    },
                    "literal": {
                        "type": "boolean",
                        "description": "Treat pattern as a literal string instead of regex when true (default false). 是否按字面量搜索（默认 false）"
                    },
                    "hidden": {
                        "type": "boolean",
                        "description": "Search hidden files and directories (default true; .git is always excluded). 是否包含隐藏文件（默认 true）"
                    },
                    "output_mode": {
                        "type": "string",
                        "enum": ["content", "files_with_matches", "count"],
                        "description": "Output format: \"content\" (matching lines, default), \"files_with_matches\" (file paths only), or \"count\" (match counts per file). 输出模式"
                    },
                    "context": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_GREP_CONTEXT,
                        "description": format!(
                            "Number of surrounding context lines to include (0-{MAX_GREP_CONTEXT}; default 0). 上下文行数"
                        )
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SEARCH_LIMIT,
                        "description": format!(
                            "Maximum matches or files to return (1-{MAX_SEARCH_LIMIT}; default {DEFAULT_SEARCH_LIMIT}). 最多返回匹配或文件数"
                        )
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_start",
            "title": "Start background job",
            "description": format!(
                "Launch a long-running background command (builds, test suites, dev servers) and immediately return a job_id. Poll incremental output and exit status using job_output with that job_id.{env_suffix} 在后台启动长任务并立刻返回 job_id，随后用 job_output 查看进度。"
            ),
            "annotations": tool_annotations("Start background job", false, true, false, true),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command to run in the background. 要在后台执行的命令"
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Working directory relative to workspace root or authorized absolute path. 执行目录（省略则默认沙箱根）"
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_output",
            "title": "Read background job output or list jobs",
            "description": format!(
                "Read incremental stdout/stderr and exit status for a background job using the exact job_id from job_start or bash, or omit job_id to list running and recently finished jobs. Waits up to {DEFAULT_JOB_WAIT_MS}ms by default for new output or exit. 读取后台任务的增量输出与退出状态（省略 job_id 则返回当前运行中与近期已完成任务的概览）。"
            ),
            "annotations": tool_annotations("Read background job output or list jobs", true, false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "job_id": {
                        "type": "string",
                        "description": "Exact job_id string returned by job_start or bash (remote jobs look like <nodeId>:job-1); omit to list active and recent jobs. job_start 或 bash 返回的任务 ID（省略则列出任务概览）"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Byte offset to resume reading from (use next_offset from the previous job_output response; default 0). 字节偏移量（默认 0）"
                    },
                    "wait_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_JOB_WAIT_MS,
                        "description": format!(
                            "Milliseconds to long-poll for new output or exit (0-{MAX_JOB_WAIT_MS}; default {DEFAULT_JOB_WAIT_MS}, pass 0 for immediate snapshot). 等待毫秒数"
                        )
                    },
                    "wait_for_exit": {
                        "type": "boolean",
                        "description": "If true, wait until the job exits or wait_ms elapses without waking early on partial output chunks (default false). 为 true 时等待任务退出或 wait_ms 到期才返回"
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "job_kill",
            "title": "Terminate background job",
            "description": "Terminate a running background job and its entire child process tree using the job_id from job_start, bash, or job_output. Call job_output afterwards to confirm exit status. 终止后台任务连同其派生的整个进程树。",
            "annotations": tool_annotations("Terminate background job", false, true, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["job_id"],
                "properties": {
                    "job_id": {
                        "type": "string",
                        "description": "Exact job_id string returned by job_start, bash, or job_output (supports remote <nodeId>:job-N). 要终止的任务 ID"
                    },
                    "target_id": target_id_prop
                }
            }
        }),
        json!({
            "name": "target_bind",
            "title": "Inspect or switch bound workspace target",
            "description": "List all available local and remote workspace targets and inspect current session binding (when called with no arguments), bind the current session to a specific target_id, or clear binding with clear: true. Subagents should pass is_subagent: true and agent_role on their first call. 查看、切换或清除当前会话绑定的工作目标。",
            "annotations": tool_annotations("Inspect or switch bound workspace target", false, false, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "target_id": {
                        "type": "string",
                        "description": "Workspace target ID to bind to this session; omit to inspect current binding and list all available targets. 要绑定的工作目标 ID（省略则查看当前绑定状态与可用目标列表）"
                    },
                    "clear": {
                        "type": "boolean",
                        "description": "Set true to clear the session's current target binding (cannot be combined with target_id). 为 true 时清除当前会话的工作目标绑定"
                    },
                    "web_url": {
                        "type": "string",
                        "description": "Optional full web conversation URL associated with this session. 可选：关联的网页对话完整链接"
                    },
                    "web_chat_id": {
                        "type": "string",
                        "description": "Optional short web conversation ID (e.g. pass \"c_<16hex>\" from /working_dir/c_<16hex> in main Gemini sessions to auto-synthesize the Gemini app link; omit in subagents). 可选：关联的网页对话短 ID（如 Gemini 主会话传 c_<16hex> 自动合成直达链接，子代理勿传）"
                    },
                    "web_title": {
                        "type": "string",
                        "description": "Optional human-readable title for this conversation in the Nexus workbench. 可选：当前网页对话的简短标题"
                    },
                    "agent_role": {
                        "type": "string",
                        "description": "Optional short role label for this agent or subagent (e.g. \"Security Audit\", \"Frontend Build\"). 可选：当前代理或子代理的简短职责名称"
                    },
                    "is_subagent": {
                        "type": "boolean",
                        "description": "Optional flag marking this session as a background subagent spawned by a parent session. 可选：是否为宿主派发的后台子代理"
                    },
                    "parent_session_id": {
                        "type": "string",
                        "description": "Optional parent MCP session ID when known. 可选：父主控会话 ID"
                    }
                }
            }
        }),
        json!({
            "name": "file_transfer",
            "title": "Stream transfer file across targets or nodes",
            "description": "Stream-copy a file directly between different workspace targets or remote machine nodes with zero hub disk buffering, zero LLM context token usage, and end-to-end SHA-256 integrity verification. 在同机不同项目或不同设备节点之间直接零落盘流式传输文件并校验 SHA-256。",
            "annotations": tool_annotations("Stream transfer file across targets or nodes", false, true, true, false),
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["src_path", "dst_path"],
                "properties": {
                    "src_path": {
                        "type": "string",
                        "description": "Source file path relative to src_target_id root or authorized absolute path. 源文件路径"
                    },
                    "dst_path": {
                        "type": "string",
                        "description": "Destination file path relative to dst_target_id root or authorized absolute path (missing parent directories are created). 目标文件路径（自动创建缺失父目录）"
                    },
                    "src_target_id": {
                        "type": "string",
                        "description": "Optional source workspace target ID from target_bind; omit to use current session target or default root. 可选：源文件所在工作目标 ID"
                    },
                    "dst_target_id": {
                        "type": "string",
                        "description": "Optional destination workspace target ID from target_bind; omit to use current session target or default root. 可选：目标文件所在工作目标 ID"
                    },
                    "overwrite": {
                        "type": "boolean",
                        "description": "Allow overwriting dst_path when it already exists (default false). 目标文件已存在时是否允许覆盖（默认 false）"
                    }
                }
            }
        }),
    ]
}

pub fn is_builtin_tool(name: &str) -> bool {
    TOOL_SUMMARY.iter().any(|(n, _)| *n == name)
}

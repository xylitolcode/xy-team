use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "team",
    version = crate::config::VERSION_BANNER,
    about = "面向多个 AI Agent 的本地项目级协作 CLI",
    long_about = None,
    propagate_version = true,
)]
pub struct Cli {
    /// 输出格式
    #[arg(long, global = true, value_enum, default_value_t = Format::Text)]
    pub format: Format,

    /// 选择身份凭证（只决定读哪份凭证，身份以 token 校验为准）
    #[arg(long, global = true, value_name = "NAME")]
    pub agent: Option<String>,

    /// 写命令的幂等键
    #[arg(long, global = true, value_name = "ID")]
    pub request_id: Option<String>,

    /// 指定项目根目录，默认向上查找 .agent-team
    #[arg(long, global = true, value_name = "PATH")]
    pub project: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// 初始化项目协作空间（幂等，不覆盖已有数据）
    Init {
        /// 项目名称，默认取目录名
        #[arg(long)]
        name: Option<String>,
        /// 在指定目录初始化，默认当前目录
        #[arg(long, value_name = "PATH")]
        path: Option<PathBuf>,
    },

    /// 注册 Agent 并颁发本机凭证
    Join {
        /// 用户给它的名字，如“老金”
        #[arg(long)]
        name: String,
        /// 它实际所在的平台，如 doubao / claude-code / codex
        #[arg(long)]
        platform: Option<String>,
        /// 初始角色
        #[arg(long)]
        role: Option<String>,
        /// 逗号分隔的能力标签
        #[arg(long)]
        capabilities: Option<String>,
        /// 重新签发凭证（旧凭证立即失效）
        #[arg(long)]
        rotate: bool,
    },

    /// 认领角色
    Claim { role: String },

    /// 查看当前项目与身份
    Whoami,

    /// 列出项目内 Agent
    Agents,

    /// 列出已建表结构与 schema 版本
    Schema,

    /// 列出每条命令是否需要身份（排查"为什么非要我先 join"）
    Access,

    /// 任务相关操作
    Task {
        #[command(subcommand)]
        cmd: TaskCmd,
    },

    /// 里程碑：一组任务的边界，锁定后不再接受新任务
    Milestone {
        #[command(subcommand)]
        cmd: MilestoneCmd,
    },

    /// 临时需求备注：等主理人定性为追加 / 另开 / 不管
    Note {
        #[command(subcommand)]
        cmd: NoteCmd,
    },

    /// 项目坑：全员共享的踩坑记录
    Pit {
        #[command(subcommand)]
        cmd: PitCmd,
    },

    /// 消息相关操作
    Msg {
        #[command(subcommand)]
        cmd: MsgCmd,
    },

    /// 事件相关操作
    Event {
        #[command(subcommand)]
        cmd: EventCmd,
    },

    /// 导出全表快照
    Export {
        /// 输出文件，默认打到 stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// 只输出紧凑 JSON
        #[arg(long)]
        compact: bool,
    },

    /// 从快照整体替换导入
    Import {
        #[arg(long = "in", value_name = "PATH")]
        input: PathBuf,
        /// 目前只支持 replace（整体替换）
        #[arg(long, default_value = "replace")]
        mode: String,
        /// 允许覆盖已有业务数据
        #[arg(long)]
        force: bool,
    },

    /// 重新生成 TASKS.md 与 .agent-team/README.md（写命令会自动做，这里手动兜底）
    Render {
        /// 只检查看板是不是最新的，不写文件
        #[arg(long)]
        check: bool,
        /// 只重写 TASKS.md
        #[arg(long)]
        tasks_only: bool,
    },

    /// 清理过期数据（幂等键等）
    Gc {
        /// 删掉多少天前的幂等键
        #[arg(long, default_value_t = 7)]
        idempotency_days: i64,
    },

    /// 收起件箱：当前任务、未读消息、通知、阻塞、近期事件
    Inbox,

    /// 推荐下一步该干什么（只给建议）
    Next,

    /// 一屏简报：当前目标、进行中、异常、待定性备注。人和 Agent 都看这一屏
    Board,

    /// 当前目标：一句话说清这一阶段在干什么。只有主理人 / human 能改
    Focus {
        #[command(subcommand)]
        action: Option<FocusCmd>,
    },

    /// 项目主理人：定目标、编排任务、断死锁。不写代码、不审代码
    Steward {
        #[command(subcommand)]
        action: Option<StewardCmd>,
    },

    /// 跑一轮调度：回收僵尸持有者、解开依赖已完成的阻塞。主理人身份
    Tick {
        /// 只说会做什么，不落库
        #[arg(long)]
        dry_run: bool,
    },

    /// 工作模式：并发 / 接力 / 单人，默认 auto 现算。软约束，只改默认值与提示
    Mode {
        #[command(subcommand)]
        action: Option<ModeCmd>,
    },

    /// 下班：声明不接活。别人不再给你派活，但身份、任务、消息都留着
    Off {
        /// 为什么下班，一句话，别的 Agent 会看到
        #[arg(long)]
        reason: Option<String>,
    },

    /// 上班：撤掉下班标记，重新接活
    On,

    /// 输出 Agent 需要的上下文
    Context {
        #[arg(long)]
        task: Option<String>,
        /// 近似 token 预算
        #[arg(long)]
        budget: Option<usize>,
    },

    /// 决策记录
    Decision {
        #[command(subcommand)]
        cmd: DecisionCmd,
    },

    /// 检查版本与自更新（check 只看，apply 换二进制）
    Update {
        #[command(subcommand)]
        cmd: UpdateCmd,
    },

    /// 阻塞等待与自己相关的下一条事件
    Wait {
        /// 最多等多久，支持 30s / 5m，纯数字视为秒
        #[arg(long, default_value = "300s", value_name = "DURATION")]
        timeout: String,
        /// 轮询间隔
        #[arg(long, default_value = "1s", value_name = "DURATION")]
        interval: String,
        /// 只等指定 Agent（名字或 id）发给我的消息
        #[arg(long, value_name = "NAME")]
        from: Option<String>,
        /// 只等与指定任务相关的事件
        #[arg(long, value_name = "TASK")]
        task: Option<String>,
        /// 只等指定类型的事件
        #[arg(long = "event", value_name = "TYPE")]
        event_type: Option<String>,
        /// 一直跟着跑，来一条打一条（Ctrl-C 结束），不退出
        #[arg(long)]
        follow: bool,
        /// 从指定事件序号之后开始（默认读本机游标）
        #[arg(long, value_name = "N")]
        from_cursor: Option<i64>,
    },

    /// 一次跑一串命令，用 | 分隔（整串要加引号）
    Batch {
        /// 形如 "task start TASK-001 | task complete TASK-001"，
        /// 每段就是一条完整的 team 命令（不带 team 前缀）
        #[arg(value_name = "SCRIPT")]
        script: String,
        /// 某段失败也继续跑后面的（默认遇错即停）
        #[arg(long)]
        keep_going: bool,
    },

    /// 只读看板：给人看的项目全景（终端界面，不写库、不带身份）
    Tui,
}

#[derive(Debug, Subcommand)]
pub enum UpdateCmd {
    /// 检查版本：默认只看本机，--online 联远端
    Check {
        /// 额外检查的二进制，可重复
        #[arg(long = "path", value_name = "EXE")]
        path: Vec<PathBuf>,
        /// 指定本地 latest.json 清单
        #[arg(long, value_name = "FILE")]
        manifest: Option<PathBuf>,
        /// 联网查 GitHub Release
        #[arg(long)]
        online: bool,
        /// 覆盖仓库，默认 xylitolcode/xy-team
        #[arg(long, value_name = "OWNER/REPO")]
        repo: Option<String>,
    },
    /// 下载新版本并替换当前二进制
    Apply {
        /// 指定目标版本，默认取最新 release
        #[arg(long = "to", value_name = "VERSION")]
        to: Option<String>,
        /// 用本地 latest.json，不走网络
        #[arg(long, value_name = "FILE")]
        manifest: Option<PathBuf>,
        /// 覆盖仓库
        #[arg(long, value_name = "OWNER/REPO")]
        repo: Option<String>,
        /// 只说会做什么，不动文件
        #[arg(long)]
        dry_run: bool,
        /// 同版本也重装
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MsgCmd {
    /// 发送消息
    Send {
        /// 收件人：名字，或 role:reviewer / cap:rust 这类「谁能干这活」
        #[arg(long)]
        to: String,
        #[arg(long = "type", default_value = "request")]
        msg_type: String,
        /// 关联任务
        #[arg(long)]
        task: Option<String>,
        #[arg(long, default_value = "")]
        subject: String,
        /// 正文；不给则从 stdin 读
        #[arg(long)]
        body: Option<String>,
        /// 机器可读的结论：approved / changes_requested / comment
        #[arg(long)]
        verdict: Option<String>,
        /// 一句话说明「我要你回什么」。问人的时候务必带上，省一轮来回
        #[arg(long)]
        expects: Option<String>,
    },
    /// 列出我的消息
    List {
        /// 只看未读（pending）
        #[arg(long)]
        unread: bool,
        #[arg(long)]
        task: Option<String>,
    },
    /// 查看单条消息全文（正文、关联任务、状态）。收件人读正文自动标为已读
    Show { msg: String },
    /// 回复某条消息
    Reply {
        /// 消息编号，如 MSG-001
        msg: String,
        #[arg(long)]
        body: Option<String>,
        /// 机器可读的结论：approved / changes_requested / comment
        #[arg(long)]
        verdict: Option<String>,
    },
    /// 拒绝：不接这个活 / 不同意这个方案。必须给理由，拒绝后自动结案
    Decline {
        msg: String,
        /// 为什么拒绝，一句话。对方会直接看到
        #[arg(long)]
        reason: String,
    },
    /// 结案：这事聊完了，别再挂着。会话双方都能关
    Close { msg: String },
    /// 确认收到（不展开正文、只扫标题就算读过时用；不解除欠条）
    Ack { msg: String },
    /// 标记已解决
    Resolve { msg: String },
}

#[derive(Debug, Subcommand)]
pub enum EventCmd {
    /// 查看历史事件
    List {
        /// 从哪个事件序号之后开始
        #[arg(long, default_value_t = 0)]
        since: i64,
        #[arg(long = "type")]
        event_type: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
}

#[derive(Debug, Subcommand)]
pub enum TaskCmd {
    /// 创建任务
    Create {
        title: String,
        #[arg(long)]
        role: Option<String>,
        #[arg(long, default_value = "normal")]
        priority: String,
        #[arg(long, default_value = "")]
        description: String,
        /// 验收条件，可重复
        #[arg(long = "accept", value_name = "TEXT")]
        acceptance: Vec<String>,
        /// 挂到某条任务下，成为它的子任务
        #[arg(long, value_name = "TASK")]
        parent: Option<String>,
        /// 归属里程碑，不给就跟着父任务走
        #[arg(long, value_name = "MILESTONE")]
        milestone: Option<String>,
        /// 审核方式：cross（别人验）/ self（自己验）/ auto（提交即完成）。
        /// 不给就按当前工作模式取默认：单人 → self，其余 → cross
        #[arg(long = "review", value_name = "MODE")]
        review_mode: Option<String>,
    },
    /// 列出任务
    List {
        #[arg(long)]
        status: Option<String>,
        /// 只看我负责的
        #[arg(long)]
        mine: bool,
        /// 只看我参与（非负责人）的
        #[arg(long)]
        participating: bool,
        #[arg(long)]
        role: Option<String>,
        /// 只看某个里程碑下的
        #[arg(long, value_name = "MILESTONE")]
        milestone: Option<String>,
    },
    /// 看任务的子树（父任务与其下所有子任务）
    Tree { task: String },
    /// 列出当前身份可认领的任务
    Available {
        /// 连被硬依赖挡着的任务一起列，并说明被谁挡着、怎么解耦
        #[arg(long)]
        explain: bool,
    },
    /// 查看单个任务全貌（描述、验收、依赖、参与者、近期事件）
    Show { task: String },
    /// 认领任务
    Claim { task: String },
    /// 加入任务，成为参与者（不改负责人，只是共享上下文与通知）
    Join {
        task: String,
        /// 你在这个任务里的分工，如 backend / review
        #[arg(long)]
        role: Option<String>,
    },
    /// 退出任务；带 --member 时是创建者/审核者把人移出
    Leave {
        task: String,
        /// 要移出的 Agent 名字，默认是自己（--agent 是全局身份参数，这里用 --member）
        #[arg(long, value_name = "NAME")]
        member: Option<String>,
    },
    /// 指派任务（human / reviewer / lead）
    Assign {
        task: String,
        #[arg(long)]
        to: String,
        /// 目标已下班也照派：卡挂在他名下，等他上班再干
        #[arg(long)]
        force: bool,
    },
    /// 开始执行
    Start { task: String },
    /// 标记阻塞
    Block {
        task: String,
        #[arg(long)]
        reason: String,
    },
    /// 提交任务
    Submit { task: String },
    /// 开始审核
    Review { task: String },
    /// 打回
    Reject {
        task: String,
        #[arg(long)]
        reason: String,
    },
    /// 确认完成
    Complete { task: String },
    /// 取消任务
    Cancel { task: String },
    /// 物理删除任务（清脏数据用；作废请用 cancel）
    Delete {
        task: String,
        /// 必填，写进墓碑事件
        #[arg(long)]
        reason: String,
        /// 连这条任务的事件一起物理删除（不可逆，且会破坏审计）
        #[arg(long)]
        purge_events: bool,
    },
    /// 释放认领（只对已认领、还没开工的任务有效；开工后要换人用 transfer）
    Release { task: String },
    /// 续租：长任务久未碰账本时用它顶住领取租约，别被判成僵尸持有者
    Beat { task: String },
    /// 追加一轮：活干完了要改，在原卡下继续，不另开一张
    Append {
        task: String,
        /// 这一轮要做什么。会写进轮次记录，必须说清楚
        #[arg(long)]
        what: String,
    },
    /// 看这张卡的轮次历史
    Rounds { task: String },
    /// 记一条临时需求：用户顺口提的、还没想好怎么归，先挂在这张卡上
    Note {
        task: String,
        /// 备注正文（200 字以内）；不给则从 stdin 读
        #[arg(long)]
        body: Option<String>,
    },
    /// 在任务里发一条讨论消息（挂在卡片下，任务相关人都能看到；默认发给负责人）
    Say {
        task: String,
        /// 消息正文；不给则从 stdin 读
        body: Option<String>,
        /// 发给谁；不给就发给负责人（自己就是负责人时发给创建者 / 主理人）
        #[arg(long)]
        to: Option<String>,
        /// 消息类型，默认 request
        #[arg(long = "type", default_value = "request")]
        msg_type: String,
        #[arg(long, default_value = "")]
        subject: String,
        /// 一句话说明「我要你回什么」。问人的时候务必带上，省一轮来回
        #[arg(long)]
        expects: Option<String>,
    },
    /// 修改任务内容：必须写理由（--reason），版本号 +1，旧版本自动留快照
    Update {
        task: String,
        /// 为什么改（必填，200 字以内）：用户改主意了、范围变了、验收口径不对…
        #[arg(long)]
        reason: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// 验收条件，可重复；给了就是整套替换（最多 8 条，每条 100 字内）
        #[arg(long = "accept", value_name = "TEXT")]
        acceptance: Vec<String>,
        #[arg(long)]
        priority: Option<String>,
        #[arg(long)]
        role: Option<String>,
        /// 审核方式：cross / self / auto
        #[arg(long = "review", value_name = "MODE")]
        review_mode: Option<String>,
    },
    /// 看这张卡的版本历史；带 --version N 看某一版的完整快照
    #[command(disable_version_flag = true)]
    History {
        task: String,
        /// 看第 N 版的完整快照
        #[arg(long)]
        version: Option<i64>,
    },
    /// 转让任务：把负责人换成别人。已开工也能转，必须写原因
    Transfer {
        task: String,
        /// 接手的人（Agent 名称）
        #[arg(long)]
        to: String,
        /// 为什么转手，写进事件流给复盘用
        #[arg(long)]
        reason: String,
    },

    /// 声明 TASK 依赖另一条任务
    Depend {
        task: String,
        depends_on: String,
        /// hard / soft / interface
        #[arg(long = "type", default_value = "hard")]
        dep_type: String,
    },

    /// 解除依赖
    Undepend { task: String, depends_on: String },

    /// 查看依赖
    Deps { task: String },
}

#[derive(Debug, Subcommand)]
pub enum MilestoneCmd {
    /// 开一个里程碑
    Create {
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        /// 截止日期，YYYY-MM-DD 或 Unix 秒
        #[arg(long, value_name = "DATE")]
        due: Option<String>,
    },
    /// 列出里程碑
    List {
        #[arg(long)]
        status: Option<String>,
    },
    /// 看一个里程碑（含它下面的任务）
    Show { milestone: String },
    /// 锁定：这个范围不再接受新任务与新子任务
    Lock {
        milestone: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// 解锁：重新允许加任务
    Unlock { milestone: String },
}

#[derive(Debug, Subcommand)]
pub enum PitCmd {
    /// 记一个坑（正文有字数上限）
    Add {
        title: String,
        /// 正文；不给则从 stdin 读
        #[arg(long)]
        body: Option<String>,
        /// 关联任务
        #[arg(long)]
        task: Option<String>,
        /// 标签，逗号分隔
        #[arg(long)]
        tags: Option<String>,
    },
    /// 列出坑
    List {
        #[arg(long)]
        status: Option<String>,
        /// 按标题/正文搜索
        #[arg(long)]
        search: Option<String>,
    },
    /// 看一个坑
    Show { pit: String },
    /// 填坑
    Resolve { pit: String },
    /// 坑又冒出来了，重新打开
    Reopen { pit: String },
}

#[derive(Debug, Subcommand)]
pub enum NoteCmd {
    /// 记一条临时需求（同 `task note`）
    Add {
        task: String,
        /// 备注正文；不给则从 stdin 读
        #[arg(long)]
        body: Option<String>,
    },
    /// 列备注：默认只看待定性的
    List {
        /// pending / triaged / all
        #[arg(long, default_value = "pending")]
        status: String,
        /// 只看某张卡上的
        #[arg(long, value_name = "TASK")]
        task: Option<String>,
    },
    /// 定性：append（追加到这张卡）/ newtask（另开）/ ignore（不用管）
    Triage {
        /// 备注短码，或 id 前缀
        note: String,
        /// append / newtask / ignore
        verdict: String,
        /// 一句结论，写进备注
        #[arg(long = "as", value_name = "TEXT")]
        note_text: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum FocusCmd {
    /// 显示当前目标（同 `team focus`）
    Show,
    /// 设定当前目标
    Set {
        /// 一句话：这一阶段在做什么
        text: String,
        /// 一句话：怎么算完。没有验收标准的目标等于没定
        #[arg(long = "accept", value_name = "TEXT")]
        acceptance: Option<String>,
    },
    /// 清掉当前目标
    Clear,
}

#[derive(Debug, Subcommand)]
pub enum StewardCmd {
    /// 显示主理人与当前目标（同 `team steward`）
    Show,
    /// 接任主理人：没任命时由 human 起步，已有人时只有 human 能顶替
    Take {
        /// 为什么换人，写进事件流
        #[arg(long)]
        reason: Option<String>,
    },
    /// 把主理人交给别人：当前主理人或 human 可执行
    Transfer {
        /// 接手的人（Agent 名称）
        #[arg(long)]
        to: String,
        /// 为什么换人（必填）
        #[arg(long, default_value = "")]
        reason: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModeCmd {
    /// 显示当前模式与判据（同 `team mode`）
    Show,
    /// 锁定模式；`auto` 交回给现算
    Set {
        /// auto / concurrent / sequential / solo
        mode: String,
        /// 为什么改，写进事件流
        #[arg(long, default_value = "")]
        reason: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum DecisionCmd {
    /// 提出决策
    Propose {
        title: String,
        #[arg(long, default_value = "global")]
        scope: String,
        #[arg(long, default_value = "")]
        body: String,
        /// 取代哪条旧决策，如 DEC-001
        #[arg(long)]
        supersedes: Option<String>,
    },
    /// 定案（human / reviewer / lead）
    Accept { decision: String },
    /// 否决
    Reject { decision: String },
    /// 列出决策
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        scope: Option<String>,
    },
    /// 导出为 Markdown
    Export {
        #[arg(long)]
        status: Option<String>,
    },
}
//! 调 git：找仓库根、建 / 查 / 删 git worktree、合并回主目录。
//!
//! 和 [`crate::plugin_git`] 共用同一套调用约定（那个模块从这里搬过来）：
//! 不弹黑框、不问密码（私有仓库要先在命令行里配好凭据），失败时把 git 的报错译成中文。
//!
//! worktree 是「一个会话在自己的分支上干活」的落点：目录放在数据目录里（不往用户仓库里塞东西），
//! 分支名 `claudesktop/<月日-时分>-<3 位随机>` 就是这次任务的句柄。合并只做最稳的那条路
//! （主目录干净、停在 base 分支上时 `git merge --no-ff`），其余情况给原因和命令让用户自己来。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// worktree 的状态（会话顶栏的分支 chip 显示它）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorktreeStatus {
    /// 有改动（含未跟踪）的文件数
    pub dirty_files: usize,
    /// 比 `base` 多几个提交
    pub ahead: usize,
    /// `base` 上有几个提交它还没有
    pub behind: usize,
}

impl WorktreeStatus {
    /// 干净且没有未合并的提交：删掉 worktree 不会丢东西。
    pub fn is_disposable(&self) -> bool {
        self.dirty_files == 0 && self.ahead == 0
    }
}

/// 仓库根：`dir` 所在的 git 仓库的**主**仓库目录（worktree 里跑就返回主仓库，不是 worktree 目录）。
/// 不在 git 仓库里返回 None。
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let common = git_stdout(dir, &["rev-parse", "--git-common-dir"]).ok()?;
    let common = PathBuf::from(common.trim());
    let common = if common.is_absolute() { common } else { dir.join(common) };
    // `<主仓库>/.git` → `<主仓库>`；认不出（bare 仓库等）就退回到 --show-toplevel
    if let Some(parent) = common
        .parent()
        .filter(|_| common.file_name().is_some_and(|name| name.eq_ignore_ascii_case(".git")))
    {
        return Some(normalize(parent));
    }
    git_stdout(dir, &["rev-parse", "--show-toplevel"]).ok().map(|s| normalize(Path::new(s.trim())))
}

/// 当前 HEAD：普通 / 未提交分支上是分支名，游离时是短提交号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentBranch {
    pub name: String,
    pub detached: bool,
}

/// 从子目录也能读出当前分支。优先直接读 HEAD，不在界面刷新时起 git 子进程。
pub fn current_branch(dir: &Path) -> Option<CurrentBranch> {
    let mut cursor = dir.is_dir().then_some(dir)?;
    loop {
        let dot = cursor.join(".git");
        let gitdir = if dot.is_dir() {
            Some(dot)
        } else if dot.is_file() {
            crate::project::gitdir_target(cursor)
        } else {
            None
        };
        if let Some(gitdir) = gitdir {
            let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
            let head = head.trim();
            if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
                if branch != ".invalid" {
                    return Some(CurrentBranch { name: branch.into(), detached: false });
                }
            } else if head.len() >= 7
                && head.len() <= 64
                && head.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Some(CurrentBranch { name: head[..7].into(), detached: true });
            }
            // reftable 的 HEAD 固定写 `refs/heads/.invalid`：分支名和游离状态都让 git 判断
            if let Ok(branch) = git_stdout(dir, &["symbolic-ref", "--short", "-q", "HEAD"])
                && !branch.trim().is_empty()
            {
                return Some(CurrentBranch { name: branch.trim().into(), detached: false });
            }
            return git_stdout(dir, &["rev-parse", "--short=7", "HEAD"])
                .ok()
                .map(|hash| CurrentBranch { name: hash.trim().into(), detached: true });
        }
        cursor = cursor.parent()?;
    }
}

/// 本地分支，最近有提交的在前。
pub fn list_branches(dir: &Path) -> Result<Vec<String>, String> {
    git_stdout(
        dir,
        &["for-each-ref", "--sort=-committerdate", "--format=%(refname:short)", "refs/heads"],
    )
    .map(|out| out.lines().filter(|s| !s.is_empty()).map(str::to_string).collect())
}

/// 在这个工作目录切到已有的本地分支。同一主仓库的写操作串行。
pub fn switch_branch(dir: &Path, branch: &str) -> Result<(), String> {
    let branch = branch.trim();
    if branch.is_empty() || branch.starts_with('-') {
        return Err("分支名不合法".into());
    }
    let repo = repo_root(dir).ok_or_else(|| "这个目录不在 git 仓库里".to_string())?;
    let _guard = lock(&repo);
    git(dir, &["switch", branch]).map(|_| ())
}

/// 当前 HEAD 叫什么：在分支上是分支名，游离时为提交号（合并目标、领先几个提交都按它算）。
pub fn base_of(repo: &Path) -> Result<String, String> {
    if let Ok(branch) = git_stdout(repo, &["symbolic-ref", "--short", "-q", "HEAD"])
        && !branch.trim().is_empty()
    {
        return Ok(branch.trim().to_string());
    }
    let head = git_stdout(repo, &["rev-parse", "HEAD"])?;
    Ok(head.trim().to_string())
}

/// 新建 worktree：从 `repo` 当前 HEAD 拉一个 `branch` 分支检出到 `path`。
/// 同一主仓库的写操作串行（两个会话同时建 worktree 时 git 会抢 `.git/worktrees` 的锁）。
pub fn add_worktree(repo: &Path, path: &Path, branch: &str) -> Result<(), String> {
    add_worktree_at(repo, path, branch, "HEAD")?;
    // 数据目录在 Windows 上路径偏长：这个仓库内的文件按长路径处理（只写仓库自己的配置）
    let _ = git(path, &["config", "core.longpaths", "true"]);
    Ok(())
}

/// 从指定的提交创建 worktree。用于子任务时将父会话的 HEAD 固定为提交号。
pub fn add_worktree_at(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<(), String> {
    if base.starts_with('-') {
        return Err("无效的 worktree 基线".into());
    }
    let _guard = lock(repo);
    if path.exists() {
        return Err(format!("{} 已经存在", path.display()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建不了 {}：{e}", parent.display()))?;
    }
    git(
        repo,
        &[
            "-c",
            "core.longpaths=true",
            "worktree",
            "add",
            "-b",
            branch,
            &path.to_string_lossy(),
            base,
        ],
    )?;
    Ok(())
}

/// 把「目录没了但分支还在」的 worktree 重新检出到 `path`（用户手动删了目录 / 换了电脑）。
pub fn reattach_worktree(repo: &Path, path: &Path, branch: &str) -> Result<(), String> {
    let _guard = lock(repo);
    let _ = git(repo, &["worktree", "prune"]);
    if path.exists() {
        return Err(format!("{} 已经存在", path.display()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建不了 {}：{e}", parent.display()))?;
    }
    git(repo, &["worktree", "add", &path.to_string_lossy(), branch])?;
    Ok(())
}

/// worktree / 分支的现状：脏了几个文件、比 `base` 领先 / 落后几个提交。
pub fn status(
    repo: &Path,
    path: &Path,
    base: &str,
    branch: &str,
) -> Result<WorktreeStatus, String> {
    let porcelain = git_stdout(path, &["status", "--porcelain"])?;
    let dirty_files = porcelain.lines().filter(|l| !l.trim().is_empty()).count();
    // 分支没了（用户手动删了）：只报改动，不算领先
    let range = format!("{base}...{branch}");
    let (behind, ahead) = match git_stdout(repo, &["rev-list", "--left-right", "--count", &range]) {
        Ok(out) => {
            let mut parts = out.split_whitespace().map(|n| n.parse::<usize>().unwrap_or(0));
            (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
        }
        Err(_) => (0, 0),
    };
    Ok(WorktreeStatus { dirty_files, ahead, behind })
}

/// 分支存不存在。
pub fn branch_exists(repo: &Path, branch: &str) -> bool {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok()
}

/// 删 worktree 目录（`force` = 连没提交的改动一起删）。
pub fn remove_worktree(repo: &Path, path: &Path, force: bool) -> Result<(), String> {
    let _guard = lock(repo);
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    let path_text = path.to_string_lossy().to_string();
    args.push(&path_text);
    match git(repo, &args) {
        Ok(_) => Ok(()),
        // 目录已经被用户手动删了：清掉记录即可
        Err(e) if !path.exists() => {
            let _ = git(repo, &["worktree", "prune"]);
            if path.exists() { Err(e) } else { Ok(()) }
        }
        Err(e) => Err(e),
    }
}

/// [`dispose_worktree`] 的结果：删到哪一步、留下了什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disposal {
    /// 目录和分支都删了
    Gone,
    /// 目录删了，分支上有没合并的提交，留着（`ahead` 读不出时为 0）
    BranchKept { ahead: usize },
    /// 还有没提交的改动：什么都没动
    Dirty { files: usize },
    /// 状态读不出 / 删不掉：什么都没动，附原因
    Kept(String),
}

/// 不丢东西的前提下能删多少删多少（会话被删掉时用）：干净的连分支一起删；
/// 只有没合并的提交时删目录、留分支（提交都在分支上，随时能再检出）；有没提交的改动就整个留着。
/// 只用不强删的命令，git 认为会丢东西的一律拒绝。
pub fn dispose_worktree(repo: &Path, path: &Path, base: &str, branch: &str) -> Disposal {
    if !path.is_dir() {
        // 目录早没了：清掉记录，分支有没合并的提交就留着
        let _ = prune(repo);
        let kept = delete_branch(repo, branch, false).is_err() && branch_exists(repo, branch);
        return if kept { Disposal::BranchKept { ahead: 0 } } else { Disposal::Gone };
    }
    let status = match status(repo, path, base, branch) {
        Ok(status) => status,
        Err(err) => return Disposal::Kept(err),
    };
    if status.dirty_files > 0 {
        return Disposal::Dirty { files: status.dirty_files };
    }
    if let Err(err) = remove_worktree(repo, path, false) {
        return Disposal::Kept(err);
    }
    if delete_branch(repo, branch, false).is_err() && branch_exists(repo, branch) {
        return Disposal::BranchKept { ahead: status.ahead };
    }
    Disposal::Gone
}

/// 删分支（`force` = 连没合并的提交一起删）。
pub fn delete_branch(repo: &Path, branch: &str, force: bool) -> Result<(), String> {
    let _guard = lock(repo);
    git(repo, &["branch", if force { "-D" } else { "-d" }, branch]).map(|_| ())
}

/// 清掉主仓库里指向已删除目录的 worktree 记录。
pub fn prune(repo: &Path) -> Result<(), String> {
    let _guard = lock(repo);
    git(repo, &["worktree", "prune"]).map(|_| ())
}

/// 把 worktree 里没提交的改动提交掉（合并前用）；没有改动时什么都不做。
/// 返回是否真的提交了。
pub fn commit_all(path: &Path, message: &str) -> Result<bool, String> {
    let changes = git_stdout(path, &["status", "--porcelain"])?;
    if !changes.lines().any(|l| !l.trim().is_empty()) {
        return Ok(false);
    }
    git(path, &["add", "-A"])?;
    let message =
        if message.trim().is_empty() { "claudesktop: 会话改动" } else { message.trim() };
    git(path, &["commit", "-q", "-m", message])?;
    Ok(true)
}

/// 为什么现在不能合并回主目录：主目录不在 `base` 分支上，或者有没提交的改动。
pub fn merge_blocker(repo: &Path, base: &str) -> Option<String> {
    let current = base_of(repo).unwrap_or_default();
    if current != base {
        return Some(format!("主目录现在不在 {base} 分支上（停在 {current}）"));
    }
    match git_stdout(repo, &["status", "--porcelain"]) {
        Ok(out) if out.lines().any(|l| !l.trim().is_empty()) => {
            Some("主目录里有还没提交的改动".into())
        }
        _ => None,
    }
}

/// 主目录 `git merge --no-ff <branch>`；冲突就 `merge --abort` 退回原样。
/// 返回成功时的 git 输出。
pub fn merge_into_base(repo: &Path, branch: &str, base: &str) -> Result<String, String> {
    if let Some(reason) = merge_blocker(repo, base) {
        return Err(reason);
    }
    let guard = lock(repo);
    match git(repo, &["merge", "--no-ff", "--no-edit", branch]) {
        Ok(out) => {
            drop(guard);
            Ok(out)
        }
        Err(e) => {
            let _ = git(repo, &["merge", "--abort"]);
            drop(guard);
            Err(format!("{e}\n（已经在主目录里退回到合并前，先让这个会话把 {base} 合并进来再来）"))
        }
    }
}

/// 合并 / 删分支这类要在主目录里跑的命令串：拒绝合并时展示给用户，自己复制到命令行去跑。
pub fn merge_commands(repo: &Path, branch: &str) -> String {
    format!("cd \"{}\"\ngit checkout <base>\ngit merge --no-ff {branch}", repo.display())
}

/// 新分支名：`claudesktop/<月日-时分>-<3 位随机>`。`offset` 是本地时区相对 UTC 的秒数。
pub fn new_branch_name(now_ms: u64, offset_secs: i64) -> String {
    let local = (now_ms / 1000) as i64 + offset_secs;
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let (month, day) = civil_month_day(days);
    let (hour, minute) = (secs / 3600, (secs % 3600) / 60);
    format!("claudesktop/{month:02}{day:02}-{hour:02}{minute:02}-{}", suffix())
}

/// 三个随机字符（小写字母 + 数字）：同一分钟里连开几个会话时不撞名。
fn suffix() -> String {
    use std::hash::{BuildHasher, Hasher};
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64),
    );
    hasher.write_u32(std::process::id());
    let mut bits = hasher.finish();
    (0..3)
        .map(|_| {
            let c = CHARS[(bits % CHARS.len() as u64) as usize] as char;
            bits /= CHARS.len() as u64;
            c
        })
        .collect()
}

/// 从 1970-01-01 起的天数 → (月, 日)，不管上一年（Howard Hinnant 的 civil_from_days）。
fn civil_month_day(days: i64) -> (u32, u32) {
    let z = days + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (month, day)
}

/// 同一个主仓库的 git 写操作串行执行。
/// 每个仓库一把进程内长驻的锁（`Box::leak`：每个仓库一次，几十字节，够小）。
fn lock(repo: &Path) -> std::sync::MutexGuard<'static, ()> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, &'static Mutex<()>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(Mutex::default);
    let key = normalize(repo);
    let handle = *locks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(key)
        .or_insert_with(|| Box::leak(Box::new(Mutex::new(()))));
    // 锁中毒（另一个线程 panic 了）不算错：git 的状态在磁盘上，继续就行
    handle.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 规范化路径（能 canonicalize 就 canonicalize；Windows 上大小写统一到实际的那个）。
pub fn normalize(path: &Path) -> PathBuf {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    // `\\?\C:\x` 这种前缀不展示给用户
    match path.to_string_lossy().strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

/// 两个路径是不是同一个目录（`canonicalize` 了不一样的一律算不一样）。
pub fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// 相对基线分支：普通仓库依次试「上游分支的短名」→ `origin/HEAD` 指向的分支 →
/// `main` → `master`，并且**一定不等于当前分支**（否则比较的是 `HEAD...HEAD`，永远为空）。
/// 找不到可对比的基线时返回 None，调用方提示「当前分支没有可对比的基线」。
///
/// worktree 会话不走这里：那条分支的基线由创建 worktree 时记下的 `base` 决定。
pub fn default_base(dir: &Path) -> Option<String> {
    let current = current_branch(dir).map(|b| b.name);
    let candidates: Vec<String> = [
        git_stdout(dir, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"])
            .ok()
            .map(|s| s.trim().to_string()),
        git_stdout(dir, &["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"])
            .ok()
            .map(|s| s.trim().trim_start_matches("origin/").to_string()),
        Some("main".to_string()),
        Some("master".to_string()),
    ]
    .into_iter()
    .flatten()
    .filter(|name| !name.is_empty())
    .collect();
    for name in candidates {
        if current.as_deref() == Some(name.as_str()) || name.starts_with('-') {
            continue;
        }
        // 用 `rev-parse --verify` 而不是 `branch_exists`：候选里可能是 `origin/main`
        // 这种远端跟踪引用，后者只查 `refs/heads/` 会误判成不存在
        if rev_exists(dir, &name) {
            return Some(name);
        }
    }
    None
}

/// 这个 rev（分支名 / `origin/x` / 提交号）在这里解析得出来吗。
pub fn rev_exists(dir: &Path, rev: &str) -> bool {
    !rev.trim().is_empty()
        && !rev.starts_with('-')
        && git(dir, &["rev-parse", "--verify", "--quiet", rev]).is_ok()
}

/// 跑一条 git 命令：不弹黑框、不问密码；失败时带上 git 的报错（译成中文）。
/// 成功时返回 stdout，stdout 为空时退回 stderr（`clone` / `pull` 的进度写在那儿）。
/// 要解析输出的（`status --porcelain` 等）用 [`git_stdout`]，别把 stderr 的警告当成输出。
pub fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let (out, err) = run(cwd, args)?;
    Ok(if out.is_empty() { err } else { out })
}

/// 同 [`git`]，但只要 stdout（stderr 里的警告不混进来）。
pub fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String, String> {
    run(cwd, args).map(|(out, _)| out)
}

/// 工作区未提交的改动（Git Scope 的「未提交」档）：已跟踪文件的 staged + unstaged 合并，
/// 未跟踪文件另由 [`untracked_files`] 列出（它们没有 base 版本可 diff，不硬造一条）。
///
/// 非 Git 目录返回 `None`（调用方据此把 Git 相关档位隐掉），空仓库（还没有 HEAD）
/// 退回 `git diff` + `git diff --cached`。
///
/// **工作目录用 `dir` 本身，不用 [`repo_root`]**：在 worktree 会话里 `repo_root` 给的是
/// 主仓库目录（见它自己的注释），拿它跑 diff 会把主仓库的改动当成这个会话的。
pub fn working_tree_diff(dir: &Path) -> Option<String> {
    repo_root(dir)?;
    let mut out =
        git_stdout(dir, &["diff", "--no-ext-diff", "--no-color", "HEAD"]).unwrap_or_else(|_| {
            // 还没有第一个 commit：HEAD 不存在，分开取「工作区 vs 索引」和「索引 vs HEAD」
            let work =
                git_stdout(dir, &["diff", "--no-ext-diff", "--no-color"]).unwrap_or_default();
            let staged = git_stdout(dir, &["diff", "--no-ext-diff", "--cached", "--no-color"])
                .unwrap_or_default();
            format!("{work}{staged}")
        });
    if out.trim().is_empty() {
        out = String::new();
    }
    Some(out)
}

/// 相对基线分支的改动（Git Scope 的「相对基线」档）：`git diff <base>...HEAD`，
/// 三点比较的是「从共同祖先到 HEAD」，也就是这条分支自己加的东西。
///
/// `base` 会进命令行参数位，所以拒绝以 `-` 开头的值（`git diff --output=...` 那种注入）。
pub fn branch_diff(dir: &Path, base: &str) -> Option<String> {
    let base = base.trim();
    if base.is_empty() || base.starts_with('-') || repo_root(dir).is_none() {
        return None;
    }
    let range = format!("{base}...HEAD");
    git_stdout(dir, &["diff", "--no-ext-diff", "--no-color", &range]).ok()
}

/// 未跟踪的文件（相对仓库根的路径）。它们没有 base 版本，只有整份内容。
pub fn untracked_files(dir: &Path) -> Vec<PathBuf> {
    if repo_root(dir).is_none() {
        return Vec::new();
    }
    let Ok(text) = git_stdout(dir, &["ls-files", "--others", "--exclude-standard"]) else {
        return Vec::new();
    };
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(|line| dir.join(line)).collect()
}

/// 跑 git，成功时返回 (stdout, stderr)。
fn run(cwd: &Path, args: &[&str]) -> Result<(String, String), String> {
    let mut command = Command::new("git");
    command
        // 中文 / 空格文件名不要被转义成 `\346\226\207`（面板里要直接显示）
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(cwd)
        // 要凭据时直接失败，别等一个看不见的输入（Git Credential Manager 也别弹窗）
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command.output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "找不到 git：先安装 Git，并确认它在 PATH 里".to_string(),
        _ => format!("git 起不来：{e}"),
    })?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if output.status.success() {
        Ok((text(&output.stdout), text(&output.stderr)))
    } else {
        Err(explain_git_error(&text(&output.stderr)))
    }
}

/// git 的报错 → 中文原因：常见的几种（仓库不存在 / 要登录 / 连不上 / 本地改过）说人话，
/// 其余留 git 原文的最后几行。
pub fn explain_git_error(stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    if has("could not read username")
        || has("terminal prompts disabled")
        || has("authentication failed")
    {
        return "这个仓库要登录才能访问：私有仓库请先在命令行里配好 git 凭据（装的时候不会弹窗要密码）"
            .into();
    }
    if has("repository not found")
        || has("does not appear to be a git repository")
        || has("correct access rights")
    {
        return "找不到这个仓库，或者没有访问权限：检查地址拼写；私有仓库请先在命令行里配好 git 凭据"
            .into();
    }
    if has("could not resolve host") {
        return "连不上仓库所在的网站：检查网络和地址拼写".into();
    }
    if has("connection timed out") || has("failed to connect") || has("connection refused") {
        return "连不上仓库：检查网络或代理设置".into();
    }
    if has("already used by worktree") || has("already checked out at") {
        return "这个分支已经在另一个 worktree 里检出了，不能在主目录重复切换".into();
    }
    if has("not possible to fast-forward") || has("diverging") || has("would be overwritten") {
        return "目录里有本地改动和这次操作冲突（会被覆盖 / 分叉了）：先在命令行里提交或处理掉这些改动"
            .into();
    }
    let tail: Vec<&str> = stderr.lines().rev().take(3).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    if tail.is_empty() { "git 失败了".into() } else { tail.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 机器上没有 git 时这些测试跳过（不算失败）。
    fn has_git() -> bool {
        Command::new("git").arg("--version").output().is_ok()
    }

    fn run(cwd: &Path, args: &[&str]) {
        let out = Command::new("git").args(args).current_dir(cwd).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cd-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 临时目录里起一个提交了一个文件的仓库，返回 (顶层目录, 仓库)。
    fn repo(name: &str) -> Option<(PathBuf, PathBuf)> {
        if !has_git() {
            return None;
        }
        let base = tmp(name);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.email", "t@example.com"]);
        run(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "一").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "第一版"]);
        Some((base, repo))
    }

    #[test]
    fn finds_the_main_repo_from_a_worktree() {
        let Some((base, repo)) = repo("root") else {
            return;
        };
        let canonical = normalize(&repo);
        assert_eq!(repo_root(&repo).as_deref(), Some(canonical.as_path()));
        let wt = base.join("wt");
        add_worktree(&repo, &wt, "claudesktop/x").unwrap();
        // worktree 自己也是仓库根（项目配置按它读），但主仓库要能从那儿找回来
        assert_eq!(repo_root(&wt).as_deref(), Some(canonical.as_path()));
        // 不是仓库的目录
        assert!(repo_root(&base.join("nope")).is_none());
        remove_worktree(&repo, &wt, true).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn creates_reports_and_removes_a_worktree() {
        let Some((base, repo)) = repo("lifecycle") else {
            return;
        };
        let wt = base.join("wt");
        let branch = new_branch_name(1_700_000_000_000, 0);
        assert!(branch.starts_with("claudesktop/"), "{branch}");
        assert_eq!(base_of(&repo).unwrap(), "main");
        add_worktree(&repo, &wt, &branch).unwrap();
        assert!(wt.join("a.txt").is_file());
        assert_eq!(base_of(&wt).unwrap(), branch);

        // 干净、没有新提交 → 可以丢
        let s = status(&repo, &wt, "main", &branch).unwrap();
        assert_eq!(s, WorktreeStatus { dirty_files: 0, ahead: 0, behind: 0 });
        assert!(s.is_disposable());

        // 改一个文件 + 加一个文件
        std::fs::write(wt.join("a.txt"), "二").unwrap();
        std::fs::write(wt.join("b.txt"), "新").unwrap();
        let s = status(&repo, &wt, "main", &branch).unwrap();
        assert_eq!(s.dirty_files, 2);

        // 不提交：带 force 才能删
        assert!(remove_worktree(&repo, &wt, false).is_err());
        commit_all(&wt, "改").unwrap();
        let s = status(&repo, &wt, "main", &branch).unwrap();
        assert_eq!((s.dirty_files, s.ahead), (0, 1));

        // 合并回主目录 → 主目录拿到改动，分支不再领先
        assert!(merge_blocker(&repo, "main").is_none());
        merge_into_base(&repo, &branch, "main").unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "二");
        assert!(repo.join("b.txt").is_file());
        assert_eq!(status(&repo, &wt, "main", &branch).unwrap().ahead, 0);

        remove_worktree(&repo, &wt, false).unwrap();
        assert!(!wt.exists());
        delete_branch(&repo, &branch, false).unwrap();
        assert!(!branch_exists(&repo, &branch));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn worktrees_from_a_fixed_commit_keep_parallel_edits_separate() {
        let Some((root, repo)) = repo("isolated-parallel") else {
            return;
        };
        let base = git_stdout(&repo, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(repo.join("a.txt"), "父暂存").unwrap();
        run(&repo, &["add", "a.txt"]);
        std::fs::write(repo.join("a.txt"), "父工作区").unwrap();
        std::fs::write(repo.join("local.txt"), "只在父目录").unwrap();

        let a = root.join("a");
        let b = root.join("b");
        std::thread::scope(|scope| {
            let first = scope.spawn(|| add_worktree_at(&repo, &a, "claudesktop/first", &base));
            let second = scope.spawn(|| add_worktree_at(&repo, &b, "claudesktop/second", &base));
            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();
        });
        for tree in [&a, &b] {
            assert_eq!(std::fs::read_to_string(tree.join("a.txt")).unwrap(), "一");
            assert!(!tree.join("local.txt").exists());
        }
        std::fs::write(a.join("a.txt"), "答案甲").unwrap();
        std::fs::write(b.join("a.txt"), "答案乙").unwrap();
        let first = working_tree_diff(&a).unwrap();
        let second = working_tree_diff(&b).unwrap();
        assert!(first.contains("+答案甲") && !first.contains("答案乙"));
        assert!(second.contains("+答案乙") && !second.contains("答案甲"));
        assert!(commit_all(&b, "记录乙的改动").unwrap());
        let committed = branch_diff(&b, &base).unwrap();
        assert!(committed.contains("+答案乙") && !committed.contains("答案甲"));
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "父工作区");
        assert_eq!(git_stdout(&repo, &["show", ":a.txt"]).unwrap(), "父暂存");
        assert_eq!(
            dispose_worktree(&repo, &a, &base, "claudesktop/first"),
            Disposal::Dirty { files: 1 }
        );
        assert!(a.join("a.txt").is_file());
        remove_worktree(&repo, &a, true).unwrap();
        remove_worktree(&repo, &b, true).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 主目录不在 base 分支上 / 有没提交的改动：不合并，说清原因
    #[test]
    fn refuses_to_merge_into_a_busy_main_directory() {
        let Some((base, repo)) = repo("blocked") else {
            return;
        };
        let wt = base.join("wt");
        add_worktree(&repo, &wt, "claudesktop/y").unwrap();
        std::fs::write(wt.join("a.txt"), "二").unwrap();
        commit_all(&wt, "改").unwrap();

        // 主目录有没提交的改动
        std::fs::write(repo.join("a.txt"), "本地改过").unwrap();
        let reason = merge_blocker(&repo, "main").unwrap();
        assert!(reason.contains("还没提交"), "{reason}");
        assert!(merge_into_base(&repo, "claudesktop/y", "main").is_err());
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "本地改过");

        // 主目录停在别的分支上
        run(&repo, &["checkout", "-q", "-b", "other"]);
        let reason = merge_blocker(&repo, "main").unwrap();
        assert!(reason.contains("不在 main 分支"), "{reason}");
        let commands = merge_commands(&repo, "claudesktop/y");
        assert!(commands.contains("git merge --no-ff claudesktop/y"), "{commands}");

        remove_worktree(&repo, &wt, true).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 目录被手动删掉后重新检出；分支也没了就不再算 worktree
    #[test]
    fn reattaches_a_lost_worktree() {
        let Some((base, repo)) = repo("reattach") else {
            return;
        };
        let wt = base.join("wt");
        add_worktree(&repo, &wt, "claudesktop/z").unwrap();
        std::fs::write(wt.join("a.txt"), "二").unwrap();
        commit_all(&wt, "改").unwrap();
        std::fs::remove_dir_all(&wt).unwrap();
        assert!(!wt.exists());
        reattach_worktree(&repo, &wt, "claudesktop/z").unwrap();
        assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "二");
        assert!(branch_exists(&repo, "claudesktop/z"));
        delete_branch(&repo, "claudesktop/不存在", true).unwrap_or_default();
        remove_worktree(&repo, &wt, true).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 删会话时的清理：只删不会丢东西的部分
    #[test]
    fn disposes_only_what_can_be_recovered() {
        let Some((base, repo)) = repo("dispose") else {
            return;
        };
        // 干净的：目录和分支都删
        let clean = base.join("clean");
        add_worktree(&repo, &clean, "claudesktop/clean").unwrap();
        assert_eq!(dispose_worktree(&repo, &clean, "main", "claudesktop/clean"), Disposal::Gone);
        assert!(!clean.exists() && !branch_exists(&repo, "claudesktop/clean"));

        // 有没提交的改动：原样留着
        let dirty = base.join("dirty");
        add_worktree(&repo, &dirty, "claudesktop/dirty").unwrap();
        std::fs::write(dirty.join("new.txt"), "新").unwrap();
        assert_eq!(
            dispose_worktree(&repo, &dirty, "main", "claudesktop/dirty"),
            Disposal::Dirty { files: 1 }
        );
        assert!(dirty.join("new.txt").is_file());

        // 只有没合并的提交：删目录、留分支
        commit_all(&dirty, "改").unwrap();
        assert_eq!(
            dispose_worktree(&repo, &dirty, "main", "claudesktop/dirty"),
            Disposal::BranchKept { ahead: 1 }
        );
        assert!(!dirty.exists() && branch_exists(&repo, "claudesktop/dirty"));
        // 目录已经没了、分支还领先：分支照样留着
        assert_eq!(
            dispose_worktree(&repo, &dirty, "main", "claudesktop/dirty"),
            Disposal::BranchKept { ahead: 0 }
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reads_and_switches_local_branches() {
        let Some((base, repo)) = repo("branches") else {
            return;
        };
        assert_eq!(
            current_branch(&repo),
            Some(CurrentBranch { name: "main".into(), detached: false })
        );
        let child = repo.join("nested/deep");
        std::fs::create_dir_all(&child).unwrap();
        assert_eq!(current_branch(&child).unwrap().name, "main");
        run(&repo, &["branch", "older"]);
        run(&repo, &["switch", "-c", "newer"]);
        // committerdate 只精确到秒：隔开一秒，排序断言才不会和 older 撞在同一时间片
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(repo.join("a.txt"), "另一版").unwrap();
        run(&repo, &["commit", "-qam", "另一版"]);
        assert_eq!(list_branches(&repo).unwrap().first().map(String::as_str), Some("newer"));
        switch_branch(&child, "main").unwrap();
        assert_eq!(current_branch(&child).unwrap().name, "main");
        assert!(switch_branch(&repo, "-bad").is_err());

        run(&repo, &["switch", "--detach", "-q"]);
        let detached = current_branch(&child).unwrap();
        assert!(detached.detached && detached.name.len() == 7);
        run(&repo, &["switch", "-q", "main"]);
        let wt = base.join("wt");
        add_worktree(&repo, &wt, "occupied").unwrap();
        assert_eq!(current_branch(&wt).unwrap().name, "occupied");
        assert!(switch_branch(&repo, "occupied").unwrap_err().contains("另一个 worktree"));
        std::fs::write(repo.join("a.txt"), "冲突").unwrap();
        std::fs::write(repo.join("only-main.txt"), "主分支").unwrap();
        run(&repo, &["add", "only-main.txt"]);
        run(&repo, &["commit", "-qm", "主分支新增"]);
        std::fs::write(repo.join("only-main.txt"), "没提交的冲突").unwrap();
        assert!(switch_branch(&repo, "older").is_err());
        remove_worktree(&repo, &wt, true).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reads_an_unborn_branch_without_running_git() {
        if !has_git() {
            return;
        }
        let base = tmp("unborn");
        run(&base, &["init", "-q", "-b", "empty"]);
        assert_eq!(
            current_branch(&base),
            Some(CurrentBranch { name: "empty".into(), detached: false })
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 分支名：本地时间的「月日-时分」+ 3 位随机
    #[test]
    fn branch_names_carry_the_local_time() {
        // 2023-11-14 22:13:20 UTC
        let name = new_branch_name(1_700_000_000_000, 0);
        assert!(name.starts_with("claudesktop/1114-2213-"), "{name}");
        // 东八区：第二天早上六点
        let name = new_branch_name(1_700_000_000_000, 8 * 3600);
        assert!(name.starts_with("claudesktop/1115-0613-"), "{name}");
        assert_eq!(name.rsplit('-').next().unwrap().len(), 3);
        // 同一分钟两次不一样的分支名
        assert_ne!(new_branch_name(1_700_000_000_000, 0), new_branch_name(1_700_000_000_000, 0));
    }

    #[test]
    fn explains_common_git_errors() {
        let missing = "fatal: '/tmp/nope' does not appear to be a git repository\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.";
        assert!(explain_git_error(missing).starts_with("找不到这个仓库"));
        let login =
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled";
        assert!(explain_git_error(login).starts_with("这个仓库要登录"));
        assert!(
            explain_git_error("fatal: unable to access 'https://x/': Could not resolve host: x")
                .starts_with("连不上仓库所在的网站")
        );
        // 认不出的：留原文最后几行
        assert_eq!(explain_git_error("a\nb\nc\nd"), "b\nc\nd");
    }
}

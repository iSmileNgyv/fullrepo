//! Repository rules (phase E): repository-wide guard rails that apply to humans and AI alike.
//!
//! Every write path (push, web commit, branch merge, PR merge) calls the same evaluator inside its
//! transaction, before the branch head becomes visible. All rules are off by default.
use crate::{
    api_date, audit,
    auth::{now, ActorKind, User},
    branches,
    commits::Graph,
    error::{ApiError, Input, Result},
    files::read_blob,
    merge,
    path_rules::changed_paths,
    repositories::{authorized, lock, Access, Repository},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDateTime;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashSet};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/rules", get(list))
        .route(
            "/api/repositories/{key}/rules/{kind}",
            axum::routing::put(update),
        )
        .route(
            "/api/repositories/{key}/pull-requests/{id}/checks",
            get(checks),
        )
        .route(
            "/api/repositories/{key}/pull-requests/{id}/approval",
            post(approve).delete(withdraw),
        )
}

pub const BLOCKED_PATHS: &str = "blocked_paths";
pub const PROTECTED_PATHS: &str = "protected_paths";
pub const BRANCH_REVIEW: &str = "branch_review";
pub const SECRET_SCAN: &str = "secret_scan";
pub const COMMIT_TASK_REFERENCE: &str = "commit_task_reference";
pub const AI_CHANGES_HUMAN_APPROVAL: &str = "ai_changes_human_approval";
pub const FINDINGS_BLOCK_MERGE: &str = "findings_block_merge";

const KINDS: [&str; 7] = [
    BLOCKED_PATHS,
    PROTECTED_PATHS,
    BRANCH_REVIEW,
    SECRET_SCAN,
    COMMIT_TASK_REFERENCE,
    AI_CHANGES_HUMAN_APPROVAL,
    FINDINGS_BLOCK_MERGE,
];

const MAX_PATTERNS: usize = 50;
const MAX_PATTERN_LEN: usize = 512;
const MAX_BRANCHES: usize = 50;
const MAX_EXTRA_REGEXES: usize = 20;
const MAX_SCAN_BYTES: i64 = 1024 * 1024;
const SEVERITIES: [&str; 5] = ["info", "low", "medium", "high", "critical"];

fn description(kind: &str) -> &'static str {
    match kind {
        BLOCKED_PATHS => "Changes to files matching these patterns (secrets, keys) are rejected everywhere, including merges.",
        PROTECTED_PATHS => "Files matching these patterns cannot be changed directly on the listed branches; changes arrive only through a pull request with a human approval.",
        BRANCH_REVIEW => "The listed branches accept changes only through pull requests that have the required number of human approvals.",
        SECRET_SCAN => "Added lines of text files are scanned for credentials (cloud keys, private keys, tokens, passwords); a hit rejects the change.",
        COMMIT_TASK_REFERENCE => "Every new commit message on the listed branches must contain a task reference matching the pattern.",
        AI_CHANGES_HUMAN_APPROVAL => "AI actors cannot change the default branch directly, and a pull request that contains AI changes needs a human approval.",
        FINDINGS_BLOCK_MERGE => "A branch or pull request cannot be merged while it has unresolved findings of the listed severities.",
        _ => "",
    }
}

// ---------------------------------------------------------------------------------- configs

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct BlockedPaths {
    patterns: Vec<String>,
}

impl Default for BlockedPaths {
    fn default() -> Self {
        Self {
            patterns: strings(&[".env", ".env.*", "**/*.pem", "**/id_rsa"]),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct ProtectedPaths {
    patterns: Vec<String>,
    branches: Vec<String>,
}

impl Default for ProtectedPaths {
    fn default() -> Self {
        Self {
            patterns: strings(&["**/migrations/**"]),
            branches: strings(&["main"]),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct BranchReview {
    branches: Vec<String>,
    approvals: i64,
}

impl Default for BranchReview {
    fn default() -> Self {
        Self {
            branches: strings(&["main"]),
            approvals: 1,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default, rename_all = "camelCase")]
struct SecretScan {
    extra_patterns: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct TaskReference {
    pattern: String,
    branches: Vec<String>,
}

impl Default for TaskReference {
    fn default() -> Self {
        Self {
            pattern: "[A-Z][A-Z0-9]+-[0-9]+".into(),
            branches: Vec::new(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoConfig {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FindingsBlock {
    severities: Vec<String>,
}

impl Default for FindingsBlock {
    fn default() -> Self {
        Self {
            severities: strings(&["high", "critical"]),
        }
    }
}

fn to_value(config: impl Serialize) -> Value {
    serde_json::to_value(config).unwrap_or_else(|_| json!({}))
}

fn default_config(kind: &str) -> Value {
    match kind {
        BLOCKED_PATHS => to_value(BlockedPaths::default()),
        PROTECTED_PATHS => to_value(ProtectedPaths::default()),
        BRANCH_REVIEW => to_value(BranchReview::default()),
        SECRET_SCAN => to_value(SecretScan::default()),
        COMMIT_TASK_REFERENCE => to_value(TaskReference::default()),
        FINDINGS_BLOCK_MERGE => to_value(FindingsBlock::default()),
        _ => json!({}),
    }
}

fn parse<T: serde::de::DeserializeOwned>(config: &Value) -> Result<T> {
    if !config.is_object() {
        return Err(ApiError::validation("config", "must be an object"));
    }
    serde_json::from_value(config.clone())
        .map_err(|error| ApiError::validation("config", &error.to_string()))
}

fn check_branches(field: &str, branches: &[String]) -> Result<()> {
    if branches.len() > MAX_BRANCHES {
        return Err(ApiError::validation(
            field,
            "At most 50 branches are allowed",
        ));
    }
    for branch in branches {
        if branch.trim().is_empty() || branch.encode_utf16().count() > 255 {
            return Err(ApiError::validation(
                field,
                "Branch names must be 1 to 255 characters",
            ));
        }
    }
    Ok(())
}

fn check_patterns(field: &str, patterns: &[String]) -> Result<()> {
    if patterns.len() > MAX_PATTERNS {
        return Err(ApiError::validation(
            field,
            "At most 50 patterns are allowed",
        ));
    }
    for pattern in patterns {
        validate_glob(pattern).map_err(|message| ApiError::validation(field, &message))?;
    }
    Ok(())
}

fn compile(field: &str, pattern: &str) -> Result<Regex> {
    if pattern.is_empty() || pattern.chars().count() > MAX_PATTERN_LEN {
        return Err(ApiError::validation(
            field,
            "Regex must be 1 to 512 characters",
        ));
    }
    RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .build()
        .map_err(|error| ApiError::validation(field, &format!("Invalid regex: {error}")))
}

/// Validates a config and returns its normalized form with every default filled in.
fn normalize(kind: &str, config: &Value) -> Result<Value> {
    Ok(match kind {
        BLOCKED_PATHS => {
            let config: BlockedPaths = parse(config)?;
            check_patterns("config.patterns", &config.patterns)?;
            to_value(config)
        }
        PROTECTED_PATHS => {
            let config: ProtectedPaths = parse(config)?;
            check_patterns("config.patterns", &config.patterns)?;
            check_branches("config.branches", &config.branches)?;
            to_value(config)
        }
        BRANCH_REVIEW => {
            let config: BranchReview = parse(config)?;
            check_branches("config.branches", &config.branches)?;
            if !(1..=5).contains(&config.approvals) {
                return Err(ApiError::validation(
                    "config.approvals",
                    "Approvals must be between 1 and 5",
                ));
            }
            to_value(config)
        }
        SECRET_SCAN => {
            let config: SecretScan = parse(config)?;
            if config.extra_patterns.len() > MAX_EXTRA_REGEXES {
                return Err(ApiError::validation(
                    "config.extraPatterns",
                    "At most 20 patterns are allowed",
                ));
            }
            for pattern in &config.extra_patterns {
                compile("config.extraPatterns", pattern)?;
            }
            to_value(config)
        }
        COMMIT_TASK_REFERENCE => {
            let config: TaskReference = parse(config)?;
            compile("config.pattern", &config.pattern)?;
            check_branches("config.branches", &config.branches)?;
            to_value(config)
        }
        AI_CHANGES_HUMAN_APPROVAL => {
            parse::<NoConfig>(config)?;
            json!({})
        }
        FINDINGS_BLOCK_MERGE => {
            let mut config: FindingsBlock = parse(config)?;
            if config.severities.is_empty()
                || config
                    .severities
                    .iter()
                    .any(|severity| !SEVERITIES.contains(&severity.as_str()))
            {
                return Err(ApiError::validation(
                    "config.severities",
                    "Use one or more of info, low, medium, high, critical",
                ));
            }
            config
                .severities
                .sort_by_key(|severity| SEVERITIES.iter().position(|known| known == severity));
            config.severities.dedup();
            to_value(config)
        }
        _ => return Err(unknown_kind(kind)),
    })
}

fn unknown_kind(kind: &str) -> ApiError {
    ApiError::new(404, "rule_not_found", format!("Unknown rule kind: {kind}"))
}

// ---------------------------------------------------------------------------------- globs

/// Rejects patterns the matcher cannot interpret; the message is shown to the caller.
pub fn validate_glob(pattern: &str) -> std::result::Result<(), String> {
    validate_glob_with_limit(pattern, MAX_PATTERN_LEN)
}

pub(crate) fn validate_glob_with_limit(
    pattern: &str,
    limit: usize,
) -> std::result::Result<(), String> {
    if pattern.is_empty() {
        return Err("Pattern must not be empty".into());
    }
    if pattern.chars().count() > limit {
        return Err(format!("Pattern must not exceed {limit} characters"));
    }
    if pattern.chars().any(char::is_control) {
        return Err("Pattern must not contain control characters".into());
    }
    if pattern.starts_with('/') {
        return Err("Pattern must not start with /".into());
    }
    let trimmed = pattern.strip_suffix('/').unwrap_or(pattern);
    if trimmed.is_empty() || trimmed.split('/').any(str::is_empty) {
        return Err("Pattern must not contain empty path segments".into());
    }
    if trimmed
        .split('/')
        .filter(|segment| *segment == "**")
        .count()
        > 4
    {
        return Err("Pattern may contain at most 4 ** segments".into());
    }
    Ok(())
}

/// Matches a repository path against a rule glob: `*` any characters except `/`, `**` any number of
/// path segments (also none), `?` one character. Without `/` the pattern matches the file name at
/// any depth; a trailing `/` matches everything below that directory.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = pattern
        .strip_suffix('/')
        .map_or_else(|| pattern.to_owned(), |directory| format!("{directory}/**"));
    if !pattern.contains('/') {
        return segment_match(&pattern, path.rsplit('/').next().unwrap_or(path));
    }
    let pattern: Vec<_> = pattern.split('/').collect();
    let path: Vec<_> = path.split('/').collect();
    segments_match(&pattern, &path)
}

/// Branch filters match the whole branch name, including any namespace segments.
pub(crate) fn branch_glob_match(pattern: &str, branch: &str) -> bool {
    let pattern: Vec<_> = pattern.split('/').collect();
    let branch: Vec<_> = branch.split('/').collect();
    segments_match(&pattern, &branch)
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((first, rest)) => path
            .split_first()
            .is_some_and(|(head, tail)| segment_match(first, head) && segments_match(rest, tail)),
    }
}

fn segment_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) && pattern[p] != '*' {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

fn any_match(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|pattern| glob_match(pattern, path))
}

// ---------------------------------------------------------------------------------- storage

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuleView {
    kind: &'static str,
    enabled: bool,
    config: Value,
    description: &'static str,
    #[serde(serialize_with = "api_date::optional")]
    updated_at: Option<NaiveDateTime>,
    updated_by: Option<String>,
}

type Row = (String, bool, Value, NaiveDateTime, Option<String>);

async fn rows(conn: &mut PgConnection, repo: i64) -> Result<Vec<Row>> {
    Ok(sqlx::query_as(
        "SELECT r.kind,r.enabled,r.config,r.updated_at,u.email
         FROM fullrepo_repo_rules r LEFT JOIN fullrepo_users u ON u.id=r.updated_by
         WHERE r.repository_id=$1",
    )
    .bind(repo)
    .fetch_all(conn)
    .await?)
}

fn views(rows: Vec<Row>) -> Vec<RuleView> {
    KINDS
        .iter()
        .map(|&kind| {
            let stored = rows.iter().find(|row| row.0 == kind);
            RuleView {
                kind,
                enabled: stored.is_some_and(|row| row.1),
                config: stored.map_or_else(|| default_config(kind), |row| row.2.clone()),
                description: description(kind),
                updated_at: stored.map(|row| row.3),
                updated_by: stored.and_then(|row| row.4.clone()),
            }
        })
        .collect()
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    let rows = rows(&mut conn, repo.id).await?;
    Ok(Json(json!({"rules":views(rows)})))
}

#[derive(Deserialize)]
struct Update {
    enabled: Option<bool>,
    config: Option<Value>,
}

async fn update(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, kind)): Path<(String, String)>,
    Input(input): Input<Update>,
) -> Result<Json<RuleView>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let kind = *KINDS
        .iter()
        .find(|known| **known == kind)
        .ok_or_else(|| unknown_kind(&kind))?;
    if input.enabled.is_none() && input.config.is_none() {
        return Err(ApiError::validation(
            "enabled",
            "enabled or config is required",
        ));
    }
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let current = rows(&mut tx, repo.id)
        .await?
        .into_iter()
        .find(|row| row.0 == kind);
    let enabled = input
        .enabled
        .unwrap_or_else(|| current.as_ref().is_some_and(|row| row.1));
    let config = match &input.config {
        Some(config) => normalize(kind, config)?,
        None => current.map_or_else(|| default_config(kind), |row| row.2),
    };
    sqlx::query(
        "INSERT INTO fullrepo_repo_rules (repository_id,kind,enabled,config,updated_at,updated_by)
         VALUES ($1,$2,$3,$4,$5,$6)
         ON CONFLICT (repository_id,kind) DO UPDATE SET enabled=$3,config=$4,updated_at=$5,updated_by=$6",
    )
    .bind(repo.id)
    .bind(kind)
    .bind(enabled)
    .bind(&config)
    .bind(now())
    .bind(user.user_id)
    .execute(&mut *tx)
    .await?;
    let rows = rows(&mut tx, repo.id).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "rule.update",
        kind,
        json!({"kind":kind,"enabled":enabled,"config":config}),
    )
    .await;
    let view = views(rows)
        .into_iter()
        .find(|view| view.kind == kind)
        .ok_or_else(|| ApiError::internal("rule vanished"))?;
    Ok(Json(view))
}

// ---------------------------------------------------------------------------------- evaluation

/// The enabled rules of one repository.
#[derive(Default)]
pub struct Rules {
    blocked: Option<BlockedPaths>,
    protected: Option<ProtectedPaths>,
    review: Option<BranchReview>,
    secrets: Option<SecretScan>,
    task: Option<TaskReference>,
    ai: bool,
    findings: Option<FindingsBlock>,
}

impl Rules {
    pub async fn load(conn: &mut PgConnection, repo: i64) -> Result<Self> {
        let rows: Vec<(String, Value)> = sqlx::query_as(
            "SELECT kind,config FROM fullrepo_repo_rules WHERE repository_id=$1 AND enabled",
        )
        .bind(repo)
        .fetch_all(conn)
        .await?;
        let mut rules = Self::default();
        for (kind, config) in rows {
            match kind.as_str() {
                BLOCKED_PATHS => rules.blocked = Some(parse(&config)?),
                PROTECTED_PATHS => rules.protected = Some(parse(&config)?),
                BRANCH_REVIEW => rules.review = Some(parse(&config)?),
                SECRET_SCAN => rules.secrets = Some(parse(&config)?),
                COMMIT_TASK_REFERENCE => rules.task = Some(parse(&config)?),
                AI_CHANGES_HUMAN_APPROVAL => rules.ai = true,
                FINDINGS_BLOCK_MERGE => rules.findings = Some(parse(&config)?),
                _ => {}
            }
        }
        Ok(rules)
    }

    pub fn is_empty(&self) -> bool {
        self.blocked.is_none()
            && self.protected.is_none()
            && self.review.is_none()
            && self.secrets.is_none()
            && self.task.is_none()
            && !self.ai
            && self.findings.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Push,
    WebCommit,
    BranchMerge,
    PullMerge(i64),
}

impl Event {
    fn direct(self) -> bool {
        !matches!(self, Self::PullMerge(_))
    }

    fn authored(self) -> bool {
        matches!(self, Self::Push | Self::WebCommit)
    }
}

pub enum Source {
    Stored(String),
    Memory(Vec<u8>),
}

/// One changed text file whose added lines are scanned for secrets.
pub struct Scan {
    pub path: String,
    pub old: Option<String>,
    pub new: Source,
}

pub struct Context<'a> {
    pub event: Event,
    /// The branch whose head moves.
    pub branch: &'a str,
    /// Merges: the branch being merged in.
    pub source: Option<&'a str>,
    pub paths: BTreeSet<String>,
    /// New commits as (id, message); push and web commit only.
    pub commits: Vec<(String, String)>,
    pub scans: Vec<Scan>,
}

pub struct Violation {
    rule: &'static str,
    message: String,
    paths: Vec<String>,
    commits: Vec<String>,
    findings: Vec<i64>,
}

impl Violation {
    fn new(rule: &'static str, message: impl Into<String>) -> Self {
        Self {
            rule,
            message: message.into(),
            paths: Vec::new(),
            commits: Vec::new(),
            findings: Vec::new(),
        }
    }

    fn details(&self) -> Value {
        let mut value = json!({});
        for (key, list) in [("paths", &self.paths), ("commits", &self.commits)] {
            if !list.is_empty() {
                value[key] = json!(list);
            }
        }
        if !self.findings.is_empty() {
            value["findings"] = json!(self.findings);
        }
        value
    }

    fn wire(&self) -> Value {
        let mut value = self.details();
        value["rule"] = json!(self.rule);
        value["message"] = json!(self.message);
        value
    }
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Approver {
    email: String,
    commit_id: String,
    current: bool,
    #[serde(skip)]
    valid: bool,
}

#[derive(Default)]
pub struct Report {
    pub violations: Vec<Violation>,
    /// Rules that were evaluated for this event, in a stable order.
    applicable: Vec<&'static str>,
    required: i64,
    approvers: Vec<Approver>,
}

impl Report {
    fn valid(&self) -> i64 {
        self.approvers
            .iter()
            .filter(|approver| approver.valid)
            .count() as i64
    }

    fn fail(&mut self, violation: Violation) {
        self.violations.push(violation);
    }
}

pub fn violation_error(violations: &[Violation]) -> ApiError {
    let first = violations
        .first()
        .map_or("Repository rules rejected the change", |first| {
            first.message.as_str()
        });
    let message = match violations.len() {
        0 | 1 => first.to_owned(),
        count => format!("{first} (and {} more rule violation(s))", count - 1),
    };
    ApiError::new(403, "rule_violation", message).with_extra(
        json!({"violations": violations.iter().map(Violation::wire).collect::<Vec<_>>()}),
    )
}

fn list_paths(paths: &[String]) -> String {
    let shown = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    match paths.len().saturating_sub(5) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

pub async fn enforce(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    context: &Context<'_>,
) -> Result<()> {
    let report = evaluate(state, conn, repo, user, context).await?;
    if report.violations.is_empty() {
        Ok(())
    } else {
        Err(violation_error(&report.violations))
    }
}

/// Checks a merge that has just been applied inside the caller's transaction.
#[allow(clippy::too_many_arguments)]
pub async fn enforce_merge(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    target: &str,
    source: &str,
    old_head: &str,
    new_head: &str,
    pull: Option<i64>,
) -> Result<()> {
    if Rules::load(conn, repo.id).await?.is_empty() {
        return Ok(());
    }
    let before = merge::snapshot(conn, repo.id, old_head).await?;
    let after = merge::snapshot(conn, repo.id, new_head).await?;
    let context = Context {
        event: pull.map_or(Event::BranchMerge, Event::PullMerge),
        branch: target,
        source: Some(source),
        paths: changed_paths(&before.files, &after.files)
            .map(str::to_owned)
            .collect(),
        commits: Vec::new(),
        scans: Vec::new(),
    };
    enforce(state, conn, repo, user, &context).await
}

async fn evaluate(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    context: &Context<'_>,
) -> Result<Report> {
    let rules = Rules::load(conn, repo.id).await?;
    let mut report = Report::default();
    if rules.is_empty() {
        return Ok(report);
    }
    let event = context.event;
    let paths: Vec<String> = context.paths.iter().cloned().collect();
    let pull = match event {
        Event::PullMerge(id) => Some(id),
        _ => None,
    };
    let mut needed = 0_i64;

    if let Some(rule) = &rules.blocked {
        report.applicable.push(BLOCKED_PATHS);
        let hits: Vec<String> = paths
            .iter()
            .filter(|path| any_match(&rule.patterns, path))
            .cloned()
            .collect();
        if !hits.is_empty() {
            let mut violation = Violation::new(
                BLOCKED_PATHS,
                format!(
                    "Changes to blocked paths are not allowed: {}",
                    list_paths(&hits)
                ),
            );
            violation.paths = hits;
            report.fail(violation);
        }
    }

    if let Some(rule) = &rules.protected {
        report.applicable.push(PROTECTED_PATHS);
        if rule.branches.iter().any(|branch| branch == context.branch) {
            let hits: Vec<String> = paths
                .iter()
                .filter(|path| any_match(&rule.patterns, path))
                .cloned()
                .collect();
            if !hits.is_empty() {
                if event.direct() {
                    let mut violation = Violation::new(
                        PROTECTED_PATHS,
                        format!(
                            "Protected paths on '{}' can only change through a pull request: {}",
                            context.branch,
                            list_paths(&hits)
                        ),
                    );
                    violation.paths = hits;
                    report.fail(violation);
                } else {
                    needed = needed.max(1);
                }
            }
        }
    }

    if let Some(rule) = &rules.review {
        report.applicable.push(BRANCH_REVIEW);
        if rule.branches.iter().any(|branch| branch == context.branch) {
            if event.direct() {
                report.fail(Violation::new(
                    BRANCH_REVIEW,
                    format!(
                        "Branch '{}' requires review: open a pull request instead of changing it directly",
                        context.branch
                    ),
                ));
            } else {
                needed = needed.max(rule.approvals);
            }
        }
    }

    if rules.ai {
        report.applicable.push(AI_CHANGES_HUMAN_APPROVAL);
        if event.direct()
            && user.actor_kind == ActorKind::Ai
            && context.branch == repo.default_branch
        {
            report.fail(Violation::new(
                AI_CHANGES_HUMAN_APPROVAL,
                format!(
                    "AI actors cannot change the default branch '{}' directly; open a pull request",
                    repo.default_branch
                ),
            ));
        }
        if let (Some(_), Some(source)) = (pull, context.source) {
            if ai_changed_branch(conn, repo.id, source).await? {
                needed = needed.max(1);
            }
        }
    }

    // Approval-based rules share one count of valid human approvals.
    if let Some(pull) = pull {
        let head = match context.source {
            Some(source) => branches::read(&mut *conn, repo.id, source)
                .await?
                .and_then(|branch| branch.head_commit_id),
            None => None,
        };
        report.approvers = approvers(conn, repo.id, pull, head.as_deref()).await?;
        report.required = needed;
        let valid = report.valid();
        if valid < needed {
            let mut gaps = Vec::new();
            if let Some(rule) = &rules.review {
                if rule.branches.iter().any(|branch| branch == context.branch) {
                    gaps.push((
                        BRANCH_REVIEW,
                        rule.approvals,
                        format!("Merging into '{}'", context.branch),
                        Vec::new(),
                    ));
                }
            }
            if let Some(rule) = &rules.protected {
                let hits: Vec<String> = paths
                    .iter()
                    .filter(|path| any_match(&rule.patterns, path))
                    .cloned()
                    .collect();
                if rule.branches.iter().any(|branch| branch == context.branch) && !hits.is_empty() {
                    gaps.push((
                        PROTECTED_PATHS,
                        1,
                        "A pull request that changes protected paths".to_owned(),
                        hits,
                    ));
                }
            }
            if rules.ai && ai_changed_branch(conn, repo.id, context.source.unwrap_or("")).await? {
                gaps.push((
                    AI_CHANGES_HUMAN_APPROVAL,
                    1,
                    "A pull request containing AI changes".to_owned(),
                    Vec::new(),
                ));
            }
            for (rule, count, what, hits) in gaps {
                if valid < count {
                    let mut violation = Violation::new(
                        rule,
                        format!(
                            "{what} needs {count} human approval(s) on the current head; has {valid}"
                        ),
                    );
                    violation.paths = hits;
                    report.fail(violation);
                }
            }
        }
    }

    if let Some(rule) = &rules.findings {
        if let Some(source) = context.source {
            report.applicable.push(FINDINGS_BLOCK_MERGE);
            let ids: Vec<i64> = sqlx::query_scalar(
                "SELECT id FROM fullrepo_findings
                 WHERE repository_id=$1 AND status IN ('open','confirmed','needs_recheck')
                   AND severity=ANY($2) AND (branch=$3 OR ($4::bigint IS NOT NULL AND pull_id=$4))
                 ORDER BY id LIMIT 50",
            )
            .bind(repo.id)
            .bind(&rule.severities)
            .bind(source)
            .bind(pull)
            .fetch_all(&mut *conn)
            .await?;
            if !ids.is_empty() {
                let mut violation = Violation::new(
                    FINDINGS_BLOCK_MERGE,
                    format!(
                        "{} unresolved finding(s) of severity {} on '{source}' must be resolved before merging",
                        ids.len(),
                        rule.severities.join("/")
                    ),
                );
                violation.findings = ids;
                report.fail(violation);
            }
        }
    }

    if event.authored() {
        if let Some(rule) = &rules.secrets {
            report.applicable.push(SECRET_SCAN);
            let hits = scan_secrets(state, conn, repo.id, rule, &context.scans).await?;
            if !hits.is_empty() {
                let places: Vec<String> = hits
                    .iter()
                    .map(|(path, line)| format!("{path}:{line}"))
                    .collect();
                let mut violation = Violation::new(
                    SECRET_SCAN,
                    format!(
                        "Possible secrets in added lines ({}); remove them and use a secret store",
                        list_paths(&places)
                    ),
                );
                violation.paths = hits
                    .iter()
                    .map(|(path, _)| path.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                report.fail(violation);
            }
        }

        if let Some(rule) = &rules.task {
            report.applicable.push(COMMIT_TASK_REFERENCE);
            let applies =
                rule.branches.is_empty() || rule.branches.iter().any(|name| name == context.branch);
            if applies {
                let pattern = compile("config.pattern", &rule.pattern)?;
                let bad: Vec<String> = context
                    .commits
                    .iter()
                    .filter(|(_, message)| !pattern.is_match(message))
                    .map(|(id, _)| id.clone())
                    .collect();
                if !bad.is_empty() {
                    let mut violation = Violation::new(
                        COMMIT_TASK_REFERENCE,
                        format!(
                            "{} commit message(s) lack a task reference matching {}",
                            bad.len(),
                            rule.pattern
                        ),
                    );
                    violation.commits = bad;
                    report.fail(violation);
                }
            }
        }
    }
    Ok(report)
}

async fn ai_changed_branch(conn: &mut PgConnection, repo: i64, branch: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_audit_events WHERE repository_id=$1 AND target=$2
         AND actor_kind='ai' AND action IN ('push','commit.create') AND outcome='allowed')",
    )
    .bind(repo)
    .bind(branch)
    .fetch_one(conn)
    .await?)
}

/// Approvals of one pull request; `valid` ones are by a human with push access who is not the
/// author, given on the current source head.
async fn approvers(
    conn: &mut PgConnection,
    repo: i64,
    pull: i64,
    head: Option<&str>,
) -> Result<Vec<Approver>> {
    Ok(sqlx::query_as(
        "SELECT u.email,a.commit_id,($3::text IS NOT NULL AND a.commit_id=$3) AS current,
            ($3::text IS NOT NULL AND a.commit_id=$3 AND a.user_id IS DISTINCT FROM p.created_by
             AND (r.owner_id=a.user_id OR u.is_admin OR coalesce(m.can_push,false))) AS valid
         FROM fullrepo_pull_approvals a
         JOIN fullrepo_pull_requests p ON p.id=a.pull_id
         JOIN fullrepo_users u ON u.id=a.user_id
         JOIN fullrepo_repositories r ON r.id=$1
         LEFT JOIN fullrepo_repo_permissions m ON m.repository_id=$1 AND m.user_id=a.user_id
         WHERE a.pull_id=$2 ORDER BY a.created_at,a.user_id",
    )
    .bind(repo)
    .bind(pull)
    .bind(head)
    .fetch_all(conn)
    .await?)
}

// ---------------------------------------------------------------------------------- secrets

pub(crate) fn builtin_secrets() -> &'static [Regex] {
    use std::sync::LazyLock;
    static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
            r"\bfr_[A-Za-z0-9_-]{43}",
            r"\bgh[pousr]_[A-Za-z0-9]{20,}",
            r"\bxox[baprs]-[A-Za-z0-9-]{10,}",
            r#"(?i)(password|secret|api[_-]?key|token)\s*[:=]\s*['"][^'"]{8,}['"]"#,
        ]
        .into_iter()
        .map(|pattern| Regex::new(pattern).expect("built-in secret pattern"))
        .collect()
    });
    &PATTERNS
}

/// `text` with everything the built-in secret patterns find replaced by `[REDACTED]`.
pub(crate) fn redact_secrets(text: &str) -> std::borrow::Cow<'_, str> {
    let mut result = std::borrow::Cow::Borrowed(text);
    for pattern in builtin_secrets() {
        if pattern.is_match(&result) {
            result =
                std::borrow::Cow::Owned(pattern.replace_all(&result, "[REDACTED]").into_owned());
        }
    }
    result
}

/// Returns (path, line) of every added line that looks like a secret; never the line itself.
async fn scan_secrets(
    state: &AppState,
    conn: &mut PgConnection,
    repo: i64,
    rule: &SecretScan,
    scans: &[Scan],
) -> Result<Vec<(String, usize)>> {
    if scans.is_empty() {
        return Ok(Vec::new());
    }
    let extra: Vec<Regex> = rule
        .extra_patterns
        .iter()
        .map(|pattern| compile("config.extraPatterns", pattern))
        .collect::<Result<_>>()?;
    let hashes: Vec<String> = scans
        .iter()
        .flat_map(|scan| {
            let new = match &scan.new {
                Source::Stored(hash) => Some(hash.clone()),
                Source::Memory(_) => None,
            };
            new.into_iter().chain(scan.old.clone())
        })
        .collect();
    let small: HashSet<String> = sqlx::query_scalar(
        "SELECT hash FROM fullrepo_blobs WHERE repository_id=$1 AND hash=ANY($2)
         AND coalesce(content_size,0)<=$3",
    )
    .bind(repo)
    .bind(&hashes)
    .bind(MAX_SCAN_BYTES)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    for scan in scans {
        let new = match &scan.new {
            Source::Stored(hash) if small.contains(hash) => read_blob(state, repo, hash).await?,
            Source::Stored(_) => continue,
            Source::Memory(bytes) if (bytes.len() as i64) <= MAX_SCAN_BYTES => bytes.clone(),
            Source::Memory(_) => continue,
        };
        let key = match &scan.new {
            Source::Stored(hash) => hash.clone(),
            Source::Memory(bytes) => fullrepo_core::ObjectId::hash_bytes(bytes).to_hex(),
        };
        if !seen.insert((scan.path.clone(), key, scan.old.clone())) {
            continue;
        }
        let Ok(new) = String::from_utf8(new) else {
            continue;
        };
        let old = match &scan.old {
            Some(hash) if small.contains(hash) => {
                String::from_utf8(read_blob(state, repo, hash).await?).unwrap_or_default()
            }
            _ => String::new(),
        };
        let before: HashSet<&str> = old.lines().collect();
        for (index, line) in new.lines().enumerate() {
            if before.contains(line) {
                continue;
            }
            if builtin_secrets()
                .iter()
                .chain(&extra)
                .any(|pattern| pattern.is_match(line))
            {
                hits.push((scan.path.clone(), index + 1));
            }
        }
    }
    Ok(hits)
}

// ---------------------------------------------------------------------------------- pull requests

struct PullInfo {
    status: String,
    source: String,
    target: String,
    author: Option<i64>,
}

async fn pull_info(conn: &mut PgConnection, repo: i64, id: i64) -> Result<PullInfo> {
    let row: Option<(String, String, String, Option<i64>)> = sqlx::query_as(
        "SELECT status,source_branch,target_branch,created_by FROM fullrepo_pull_requests
         WHERE repository_id=$1 AND id=$2",
    )
    .bind(repo)
    .bind(id)
    .fetch_optional(conn)
    .await?;
    let (status, source, target, author) = row.ok_or_else(|| {
        ApiError::new(
            404,
            "pull_request_not_found",
            format!("Pull request not found: {id}"),
        )
    })?;
    Ok(PullInfo {
        status,
        source,
        target,
        author,
    })
}

async fn checks_for(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    id: i64,
    pull: &PullInfo,
) -> Result<Value> {
    let source = branches::read(&mut *conn, repo.id, &pull.source)
        .await?
        .and_then(|branch| branch.head_commit_id);
    let target = branches::read(&mut *conn, repo.id, &pull.target)
        .await?
        .and_then(|branch| branch.head_commit_id);
    let mut paths = BTreeSet::new();
    if let (Some(source), Some(target)) = (&source, &target) {
        let graph = Graph::load(conn, repo.id).await?;
        let base = graph.merge_base(target, source).map(str::to_owned);
        let after = merge::snapshot(conn, repo.id, source).await?;
        let before = match base {
            Some(base) => merge::snapshot(conn, repo.id, &base).await?.files,
            None => Default::default(),
        };
        paths = changed_paths(&before, &after.files)
            .map(str::to_owned)
            .collect();
    }
    let context = Context {
        event: Event::PullMerge(id),
        branch: &pull.target,
        source: Some(&pull.source),
        paths,
        commits: Vec::new(),
        scans: Vec::new(),
    };
    let report = evaluate(state, conn, repo, user, &context).await?;
    let checks: Vec<Value> = report
        .applicable
        .iter()
        .map(|&rule| {
            let failed: Vec<&Violation> = report
                .violations
                .iter()
                .filter(|violation| violation.rule == rule)
                .collect();
            match failed.first() {
                Some(violation) => json!({"rule":rule,"passed":false,
                    "message":violation.message,"details":violation.details()}),
                None => json!({"rule":rule,"passed":true,"message":"Passed","details":{}}),
            }
        })
        .collect();
    Ok(json!({
        "mergeable": pull.status == "OPEN" && report.violations.is_empty(),
        "checks": checks,
        "approvals": {"required":report.required,"valid":report.valid(),"approvers":report.approvers},
    }))
}

async fn checks(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    let pull = pull_info(&mut conn, repo.id, id).await?;
    Ok(Json(
        checks_for(&state, &mut conn, &repo, &user, id, &pull).await?,
    ))
}

async fn approve(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let pull = pull_info(&mut tx, repo.id, id).await?;
    if user.actor_kind == ActorKind::Ai {
        return Err(ApiError::new(
            403,
            "human_approval_required",
            "AI actors cannot approve pull requests; a human must",
        ));
    }
    if pull.author == Some(user.user_id) {
        return Err(ApiError::new(
            403,
            "self_approval",
            "You cannot approve your own pull request",
        ));
    }
    if pull.status != "OPEN" {
        return Err(ApiError::bad("Only open pull requests can be approved"));
    }
    let head = branches::read(&mut *tx, repo.id, &pull.source)
        .await?
        .and_then(|branch| branch.head_commit_id)
        .ok_or_else(|| ApiError::bad("The source branch has no commits to approve"))?;
    sqlx::query(
        "INSERT INTO fullrepo_pull_approvals (pull_id,user_id,commit_id,created_at) VALUES ($1,$2,$3,$4)
         ON CONFLICT (pull_id,user_id) DO UPDATE SET commit_id=$3,created_at=$4",
    )
    .bind(id)
    .bind(user.user_id)
    .bind(&head)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    let result = checks_for(&state, &mut tx, &repo, &user, id, &pull).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "pull.approve",
        &id.to_string(),
        json!({"pullId":id,"commit":head}),
    )
    .await;
    Ok(Json(result))
}

async fn withdraw(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<StatusCode> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    pull_info(&mut tx, repo.id, id).await?;
    sqlx::query("DELETE FROM fullrepo_pull_approvals WHERE pull_id=$1 AND user_id=$2")
        .bind(id)
        .bind(user.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_follow_the_contract() {
        for (pattern, path, expected) in [
            (".env", ".env", true),
            (".env", "a/b/.env", true),
            (".env*", "a/b/.env.local", true),
            (".env.*", ".env", false),
            (".env.*", "x/.env.prod", true),
            ("**/*.pem", "key.pem", true),
            ("**/*.pem", "a/b/key.pem", true),
            ("**/*.pem", "a/b/key.pem.txt", false),
            ("**/id_rsa", "home/.ssh/id_rsa", true),
            ("**/migrations/**", "db/migrations/0001.sql", true),
            ("**/migrations/**", "migrations/a/b.sql", true),
            ("**/migrations/**", "db/migration/0001.sql", false),
            ("src/*.rs", "src/main.rs", true),
            ("src/*.rs", "src/a/main.rs", false),
            ("src/**/*.rs", "src/a/b/main.rs", true),
            ("src/**/*.rs", "src/main.rs", true),
            ("src/?.rs", "src/a.rs", true),
            ("src/?.rs", "src/ab.rs", false),
            ("docs/", "docs/a/b.md", true),
            ("docs/", "other/docs/a.md", false),
            ("secrets/*", "secrets/a", true),
            ("secrets/*", "secrets/a/b", false),
            ("*", "any/file", true),
            ("a*b*c", "xaYYbZZc", false),
            ("a*b*c", "aYYbZZc", true),
            ("*.md", "a/b/README.md", true),
        ] {
            assert_eq!(glob_match(pattern, path), expected, "{pattern} vs {path}");
        }
    }

    #[test]
    fn glob_validation_rejects_unusable_patterns() {
        for pattern in ["", "/abs", "a//b", "a/**/**/**/**/**/b", "a\0b"] {
            assert!(validate_glob(pattern).is_err(), "{pattern:?}");
        }
        for pattern in [".env", "**/*.pem", "docs/", "a/**/b"] {
            assert!(validate_glob(pattern).is_ok(), "{pattern:?}");
        }
        assert!(validate_glob(&"a".repeat(513)).is_err());
    }

    #[test]
    fn config_normalization_fills_defaults_and_rejects_nonsense() {
        let blocked = normalize(BLOCKED_PATHS, &json!({})).unwrap();
        assert_eq!(blocked["patterns"][0], ".env");
        assert!(normalize(BLOCKED_PATHS, &json!({"pattern":["x"]})).is_err());
        assert!(normalize(BRANCH_REVIEW, &json!({"approvals":0})).is_err());
        assert!(normalize(BRANCH_REVIEW, &json!({"approvals":6})).is_err());
        assert!(normalize(SECRET_SCAN, &json!({"extraPatterns":["("]})).is_err());
        assert!(normalize(COMMIT_TASK_REFERENCE, &json!({"pattern":"["})).is_err());
        assert!(normalize(AI_CHANGES_HUMAN_APPROVAL, &json!({"x":1})).is_err());
        assert!(normalize(FINDINGS_BLOCK_MERGE, &json!({"severities":["urgent"]})).is_err());
        assert!(normalize("nope", &json!({})).is_err());
    }

    #[test]
    fn builtin_secret_patterns_match_expected_lines() {
        let hit = |line: &str| {
            builtin_secrets()
                .iter()
                .any(|pattern| pattern.is_match(line))
        };
        assert!(hit("key = AKIAIOSFODNN7EXAMPLE"));
        assert!(hit("-----BEGIN RSA PRIVATE KEY-----"));
        assert!(hit(&format!("t={}", ["fr", &"a".repeat(43)].join("_"))));
        assert!(hit(&format!("{}_{}", "ghp", "a".repeat(36))));
        assert!(hit("password: \"hunter2hunter2\""));
        assert!(!hit("password: \"short\""));
        assert!(!hit("let password = read_password();"));
    }
}

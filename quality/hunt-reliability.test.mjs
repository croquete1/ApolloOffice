import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { Script } from "node:vm";

const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
const pipe = read("../src/pipe_impl.rs") + "\n" + read("../src/pipe_tests.rs");
const web = read("../src/web.rs");
const workers = read("../src/wk.rs");
const health = read("../src/hunt_health.rs");
const shell = read("../src/sh.rs");
const original = read("../ui/o.js");
const panels = read("../ui/p.js");
const modern = read("../ui/control-room.js");

test("diagnostic UI scripts parse and expose authenticated error history", () => {
  assert.doesNotThrow(() => new Script(original));
  assert.doesNotThrow(() => new Script(panels));
  assert.doesNotThrow(() => new Script(modern));
  assert.match(web, /\("GET", "\/api\/failures"\)/);
  assert.match(web, /"failure": j\["d"\]\["failure"\]/);
  assert.match(panels, /data-reset-hunt/);
  assert.match(panels, /Diagnóstico técnico/);
});

test("state diagnostics batch repository observations", () => {
  const backlog = web.slice(web.indexOf("fn try_issue_backlog("), web.indexOf("fn try_pr_steward_state("));
  const steward = web.slice(web.indexOf("fn try_pr_steward_state("), web.indexOf("const WORK_CLASS_SQL"));
  const blocked = health.slice(health.indexOf("pub(crate) fn try_blocked_repos("), health.indexOf("pub fn fail("));
  assert.match(web, /fn try_batch_kv_json\(/);
  assert.match(web, /select k,v from kv where k in \(select value from json_each\(\?\)\)/);
  assert.match(backlog, /try_batch_kv_json\(&a\.db, &scan_keys\)/);
  assert.doesNotMatch(backlog, /a\.db\.kg\(/);
  assert.match(steward, /select rp\.full,report\.v,error\.v/);
  assert.match(steward, /query_map\(\[\], \|row\|/);
  assert.match(steward, /map\(std::mem::take\)/);
  assert.match(steward, /const PREVIEW_LIMIT: usize = 40/);
  assert.match(steward, /prs\.partition_point/);
  assert.doesNotMatch(steward, /json_each\(/);
  assert.doesNotMatch(steward, /a\.db\.kg\(/);
  assert.match(blocked, /\.try_all\(/);
  assert.match(blocked, /snapshot_status\(a, repo, Some\(&values\)\)/);
  assert.doesNotMatch(blocked, /status\(a, repo\)/);
});

test("failure diagnostics exclude intentional drops without hiding execution failures", () => {
  const query = web.match(/select id,repo,kind,title,why,t1,[^"\n]*from jobs where st='drop'[^"\n]*limit 80/)?.[0];
  assert.ok(query, "the authenticated failures endpoint must keep its bounded query");
  assert.match(query, /coalesce\(why,''\) not in \('dropped by the owner','repository removed'\)/);
  assert.match(query, /order by t1 desc limit 80/);
  assert.doesNotMatch(query, /json_extract\(d,'\$\.failure\.stage'\) is not null/);
  const transition = web.slice(web.indexOf("fn owner_job_transition("), web.indexOf("fn remove_repository("));
  assert.match(transition, /update jobs set st='drop',why='dropped by the owner'/);
  assert.match(transition, /tx\.commit\(\)\?/);
  assert.match(web, /fn owner_transitions_refuse_stale_approval_and_rollback_on_failure\(/);
  assert.match(web, /why='repository removed'/);
});

test("repeated setup failures stop new hunts without disabling fixes", () => {
  assert.match(pipe, /crate::hunt_health::blocked\(a, &r\)/);
  assert.match(pipe, /j\.kind == "hunt"/);
  assert.match(health, /const LIMIT: i64 = 3/);
  assert.match(health, /const COOLDOWN_MS: i64 = 30 \* 60 \* 1000/);
  assert.match(health, /pub fn success/);
  assert.match(pipe, /preflight_host_error\(&preflight\)/);
  assert.match(pipe, /crate::hunt_health::blocked\(a, repo\)/);
  assert.match(pipe, /crate::app::netish\(&result\.e\)/);
  assert.match(pipe, /let occupying = on/);
  assert.match(pipe, /let _transition = a.update_transition.lock\(\).unwrap\(\)/);
});

test("preflight runs before cloning and existing setup remains mandatory", () => {
  const prep = pipe.slice(pipe.indexOf("async fn prep("), pipe.indexOf("fn rn(", pipe.indexOf("async fn prep(")));
  const tool = prep.indexOf("setup_tool(&su)");
  assert.ok(tool >= 0);
  assert.ok(prep.indexOf("setup_tool(&su)") < prep.indexOf("let mt = crate::gh::meta"));
  for (const step of ["snapshot.base.branch.clone()", "git init -q .", "git clone -q", "pull(a, j,", "source::checkout("]) {
    assert.ok(tool < prep.indexOf(step), `preflight must precede ${step}`);
  }
  assert.match(prep, /command -v node/);
  assert.match(prep, /crate::hunt_health::diagnostic/);
  assert.match(prep, /setup_transport_error\(&r\)/);
  assert.match(pipe, /crate::hunt_health::host_diagnostic/);
  assert.match(prep, /"to 1800 bash -c/);
});

test("fix jobs outrank hunts and capacity is reserved for pending fixes", () => {
  const rank = pipe.slice(pipe.indexOf("fn pick_rank("), pipe.indexOf("async fn pick(", pipe.indexOf("fn pick_rank(")));
  assert.ok(rank.indexOf('kind == "fix"') < rank.indexOf('kind == "hunt"'));
  assert.match(pipe, /uncovered_fixes > 0/);
  assert.ok(pipe.includes("st='ready' and (num<>0 or json_extract(d,'$.ext') is not null)"));
  assert.doesNotMatch(pipe, /hf \+ i64::from\(pending_fixes > 0\)/);
  assert.match(web, /"idle_reason"/);
  const state = web.slice(web.indexOf("fn try_state(a: &Ax) -> rusqlite::Result<Value>"), web.indexOf("let paused = o[", web.indexOf("fn try_state(a: &Ax) -> rusqlite::Result<Value>")));
  assert.match(state, /let admitted_ids: Vec<i64> = a\.lk\.lock\(\)\.unwrap\(\)\.iter\(\)\.copied\(\)\.collect\(\)/);
  assert.match(state, /let active_submits: Vec<i64> =\s*a\.db\.try_all\(\s*"select id from jobs where st='submit' and id in \(select value from json_each\(\?\)\)",\s*pa!\[json!\(admitted_ids\)\.to_string\(\)\],\s*\)\?\s*\.into_iter\(\)\s*\.filter_map\(\|job\| job\["id"\]\.as_i64\(\)\)\s*\.collect\(\)/);
  assert.doesNotMatch(state, /a\.db\.jg\(\*id\)/);
  assert.match(state, /let waiting = a\.db\.try_n\(\s*"select count\(\*\) from jobs where st in \('ready','submit'\)\s+and id not in \(select value from json_each\(\?\)\)",\s*pa!\[json!\(admitted_ids\)\.to_string\(\)\],\s*\)\?/);
  assert.doesNotMatch(state, /select id, st from jobs where st in \('ready','submit'\)/);
  assert.match(web, /fn state_counts_only_unadmitted_ready_and_submit_jobs\(/);
  assert.match(health, /DOCKER_AUTH_CONFIG/);
  assert.match(health, /identitytoken/);
  assert.match(panels, /data-retry-failures/);
  assert.match(panels, /Não foi possível carregar os diagnósticos/);
  assert.match(web, /let reason = if !idle \{/);
  assert.match(original, /const detail = !wk && w\.idle_reason/);
  assert.match(original, /w\.idle_reason/);
  assert.match(modern, /w\.idle_reason/);
  assert.match(modern, /s\.ops\?\.blocked_hunts/);
});

test("GitHub issue intake uses full paginated listing and atomic snapshot", () => {
  const scout = workers.slice(workers.indexOf("async fn scout1("), workers.indexOf("pub async fn scout("));
  assert.match(scout, /let scan_started = now\(\);\s*let ticket = match a\.db\.begin_issue_scan\(&r\)/);
  assert.match(scout, /scout1_with\(a, &me, &LiveScoutIo\(&a\.db\)\)\.await/);
  const transport = workers.slice(workers.indexOf("impl ScoutIo for LiveScoutIo"), workers.indexOf("async fn scout1("));
  const issues = transport.slice(transport.indexOf("async fn issues("), transport.indexOf("async fn deltas("));
  assert.match(issues, /async fn issues\(&self, repo: &str\)[\s\S]*?let grant = crate::repository::Grant::authorized\(self\.0, repo, None\)\.await\?;\s*let mut rows = crate::gh::open_issues\(&grant\)\.await\?;/);
  assert.match(issues, /rows\.retain\(\|row\| grant\.issue\(row\)\);\s*if !grant\.current\(self\.0, None\)/);
  assert.match(scout, /let is = match io\.issues\(&r\)\.await/);
  assert.ok(scout.indexOf("begin_issue_scan(&r)") < scout.indexOf("io.issues(&r).await"));
  assert.ok(scout.indexOf("io.issues(&r).await") < scout.indexOf("replace_issue_snapshot_with_ticket("));
  assert.match(scout, /replace_issue_snapshot_with_ticket\(\s*&r,\s*&is,\s*scan_started,\s*Some\(&ticket\)\s*,?\s*\)/);
  assert.match(scout, /record_issue_scan_failure_with_ticket\(\s*&r,\s*&error,\s*scan_started,\s*Some\(&ticket\)\s*,?\s*\)/);
  assert.doesNotMatch(workers, /const ISSUE_SCAN_LIMIT/);
  assert.match(shell, /"--paginate"/);
  assert.match(shell, /fn api_pages\(/);
});

test("idle Scout applies fingerprinted issue deltas and keeps full reconciliation due", () => {
  const scout = workers.slice(workers.indexOf("async fn scout1("), workers.indexOf("pub async fn scout("));
  assert.match(scout, /begin_issue_delta_scan\(&r, now\(\)\)/);
  const transport = workers.slice(workers.indexOf("impl ScoutIo for LiveScoutIo"), workers.indexOf("async fn scout1("));
  const deltas = transport.slice(transport.indexOf("async fn deltas("), transport.indexOf("async fn refs("));
  assert.match(deltas, /async fn deltas\(&self, repo: &str, since: &str\)[\s\S]*?let grant = crate::repository::Grant::authorized\(self\.0, repo, None\)\.await\?;\s*let rows = crate::gh::issue_deltas_since\(&grant, since\)\.await\?;/);
  assert.match(deltas, /if !grant\.current\(self\.0, None\) \|\| rows\.iter\(\)\.any\(\|row\| !grant\.issue\(row\)\)/);
  assert.match(scout, /io\.deltas\(&r, &since\)\.await/);
  assert.ok(scout.indexOf("begin_issue_delta_scan") < scout.indexOf("io.deltas(&r, &since).await"));
  assert.ok(scout.indexOf("io.deltas(&r, &since).await") < scout.indexOf("apply_issue_delta_with_ticket"));
  assert.match(scout, /apply_issue_delta_with_ticket\(/);
  assert.ok(scout.indexOf("apply_issue_delta_with_ticket") < scout.indexOf("begin_issue_scan(&r)"));
  assert.match(workers, /fn scout_delta_since\(receipt: &Value\)/);
  assert.match(read("../src/db.rs"), /ISSUE_FULL_RECONCILIATION_MS: i64 = 15 \* 60 \* 1000/);
  assert.match(read("../src/db.rs"), /issue_snapshot_fingerprint\(&rows\)/);
  assert.match(read("../src/db.rs"), /scan\["full_at"\] = json!\(full_at\)/);
  assert.match(read("../src/db.rs"), /pub fn begin_issue_delta_scan\(/);
  assert.match(read("../src/db.rs"), /pub fn apply_issue_delta_with_ticket\(/);
  assert.match(read("../src/gh.rs"), /sort=created&direction=asc&per_page=100&since=\{since\}/);
  assert.match(read("../src/gh.rs"), /stable_inventory_with\(\s*endpoint,\s*fetch,\s*normalize_issue_deltas/);
  const acceptance = read("./watcher_process_acceptance.py");
  assert.match(acceptance, /delta-page-failure/);
  assert.match(acceptance, /delta-drift/);
  assert.match(acceptance, /delta-restart/);
  assert.match(acceptance, /full_at/);
});

test("npm cache is persistent and npm ci is never silently bypassed", () => {
  assert.match(shell, /apollo-office-npm-downloads:\/var\/cache\/apollo-npm/);
  const workerLaunch = shell.slice(shell.indexOf("pub fn dkup("), shell.indexOf("pub async fn orph("));
  assert.doesNotMatch(workerLaunch, /-v apollo-office-npm:\/root\/\.npm/);
  assert.match(shell, /fn isolated_npm_cache_setup\(/);
  assert.match(shell, /mktemp -d \/tmp\/apollo-npm-/);
  assert.match(shell, /ln -s/);
  assert.match(shell, /export npm_config_cache/);
  assert.match(shell, /trap 'rm -rf/);
  assert.match(shell, /\.owner\.lock/);
  assert.match(shell, /flock -x 9/);
  assert.match(shell, /flock -n/);
  assert.match(shell, /-mmin \+5/);
  assert.match(shell, /npm cache clean --force/);
  assert.match(shell, /rm -rf --/);
  assert.match(shell, /_npx/);
  assert.match(pipe, /clean_idle_npm_cache\(&a, &h\)\.await/);
  const diskGuard = pipe.slice(pipe.indexOf("pub async fn guard("), pipe.indexOf("#[cfg(test)]", pipe.indexOf("pub async fn guard(")));
  assert.ok(diskGuard.indexOf("clean_idle_npm_cache(&a, &h).await") < diskGuard.indexOf("let r = disk(&a, &h).await"));
  assert.match(shell, /pub async fn hx_maintenance\(/);
  assert.match(shell, /if h\.dk && isolate_npm/);
  assert.match(web, /let active_submits: Vec<i64>/);
  assert.match(pipe, /fn docker_cache_target\(/);
  assert.match(pipe, /cache_maintenance_serializes_aliases_of_the_same_docker_target/);
  assert.match(pipe, /q\(&su\)/);
});

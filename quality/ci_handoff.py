"""Retomar uma PR sem alterar o GitHub. Python 3.10+ e gh autenticado.

python3 quality/ci_handoff.py PR > atual.json
python3 quality/ci_handoff.py PR --ci-only
Modo rápido omite revisões e sobreposições (null). missing indica ausência de prova.
python3 quality/ci_handoff.py PR --baseline anterior.json > atual.json
Variação positiva indica mais tempo. Sem pares comparáveis, changes fica vazio.
python3 quality/ci_handoff.py --self-test
python3 quality/ci_handoff.py --resume [PR] [--agent SESSAO] [--note TEXTO] [--release]
Retoma por branch ao invocar. Reservas de 1 hora entre worktrees do mesmo clone.
Notas locais sem segredos. Consultar a fonte oficial antes de executar a próxima tarefa.

Conferir a matriz Windows/Linux e a prova de aceitação por SHA.
O relatório é informativo. Não substitui revisão, aprovação ou CI obrigatório.
waiting_for_ready indica que o executor aguarda a saída de rascunho.
O estado continua pendente. Um atraso real na fila mantém o aviso check_runner.
Os tempos são por tarefa da última tentativa, não o tempo total do pipeline.
"""

from concurrent.futures import ThreadPoolExecutor
import argparse
import contextlib
import re
import sqlite3
import time
import json
import subprocess
import sys
from pathlib import Path
import unittest
from datetime import datetime
from typing import NamedTuple

REPO = "croquete1/ApolloOffice"
RUNNER_WARNING_SECONDS = 30 * 60
# Apenas mensagens completas observadas no executor. Um texto novo ou ambíguo
# não deve suprimir um aviso de atraso, mesmo numa PR em rascunho.
DRAFT_WAITS = {
    "linux": frozenset({"PC local · Docker Linux · 2/3 · Rascunho: testes rápidos passaram. Os completos correm quando o PR estiver pronto"}),
    "windows": frozenset({
        "Rascunho, corre quando o PR estiver pronto",
        "PC local · VM Windows Server 2025 · Rascunho, corre quando o PR estiver pronto · Rust MSVC, Node, identidade e recursos",
    }),
}


def api(path):
    result = subprocess.run(
        ["gh", "api", "--hostname", "github.com", "--paginate",
         f"repos/{REPO}/{path}"],
        check=True, capture_output=True, encoding="utf-8", timeout=90,
    )
    return pages(result.stdout)


def pages(raw):
    decoder = json.JSONDecoder()
    result = []
    pos = 0
    while pos < len(raw):
        if raw[pos].isspace():
            pos += 1
            continue
        page, pos = decoder.raw_decode(raw, pos)
        result.append(page)
    if not result:
        raise ValueError("Resposta vazia do GitHub.")
    return result


def rows(path, key=None):
    sep = "&" if "?" in path else "?"
    for page in api(path + sep + "per_page=100"):
        yield from page[key] if key else page


def job_info(job):
    seconds = None
    if job.get("completed_at") and job.get("started_at"):
        start, end = (datetime.fromisoformat(job[k].replace("Z", "+00:00"))
                      for k in ("started_at", "completed_at"))
        if end >= start:
            seconds = (end - start).total_seconds()
    return dict(labels=sorted(job.get("labels", [])), name=job["name"], status=job["status"], result=job["conclusion"],
                seconds=seconds, url=job["html_url"])


class PullSnapshot(NamedTuple):
    head: str
    base: str
    state: str
    branch: str
    target: str
    source_repo: str


def snapshot(pr: dict, number: int) -> PullSnapshot:
    if type(pr["number"]) is not int or pr["number"] != number or number < 1:
        raise ValueError("Número de PR inválido ou inesperado.")
    base = pr["base"]["repo"]
    source = pr["head"]["repo"]
    if not isinstance(base, dict) or base.get("full_name") != REPO or not isinstance(source, dict):
        raise ValueError("Repositório da PR inválido ou inesperado.")
    value = PullSnapshot(pr["head"]["sha"], pr["base"]["sha"], pr["state"],
                         pr["head"]["ref"], pr["base"]["ref"], source.get("full_name"))
    if (type(pr["draft"]) is not bool
            or not all(isinstance(field, str) and field and field.strip() == field for field in value)
            or not re.fullmatch(r"[^/\s]+/[^/\s]+", value.source_repo)):
        raise ValueError("Identidade ou estado da PR incompleto.")
    if any(not re.fullmatch(r"[a-f0-9]{40}", oid) or oid == "0" * 40 for oid in (value.head, value.base)):
        raise ValueError("O SHA da PR está incompleto ou é inválido.")
    return value


def status_description(item: dict) -> str:
    value = item.get("description")
    if value is None:
        return ""
    if not isinstance(value, str):
        raise ValueError("Descrição de estado inválida.")
    return value


def status_time(stamp: str) -> datetime:
    if not isinstance(stamp, str):
        raise ValueError("Data de estado inválida.")
    instant = datetime.fromisoformat(stamp[:-1] + "+00:00" if stamp.endswith("Z") else stamp)
    if instant.tzinfo is None:
        raise ValueError("Data de estado sem fuso horário.")
    return instant


def local_statuses(sha):
    # A API devolve primeiro os estados mais recentes de cada contexto.
    latest = {}
    history = {}
    for item in rows(f"commits/{sha}/statuses"):
        context = item["context"].casefold()
        history.setdefault(context, []).append(item)
        latest.setdefault(context, dict(state=item["state"], url=item.get("target_url"),
                                        description=item.get("description"),
                                        updated_at=item.get("updated_at")))
    for platform in ("linux", "windows"):
        latest.setdefault("ci-local/" + platform, dict(state="missing", url=None, description=None, updated_at=None))
    for context, events in history.items():
        latest[context]["elapsed_seconds"] = local_elapsed(events)
    return latest


def find_overlaps(number, base_ref, names):
    def inspect(n):
        common = set()
        count = 0
        for f in rows(f"pulls/{n}/files"):
            count += 1
            common.update(names.intersection((f["filename"], f.get("previous_filename"))))
        # O endpoint pode truncar a lista ao atingir 3000 ficheiros.
        if count >= 3000 and api(f"pulls/{n}")[0]["changed_files"] != count:
            raise ValueError(f"Lista de ficheiros incompleta na PR #{n}.")
        return n, sorted(common)

    others = sorted({p["number"] for p in rows("pulls?state=open")
                     if p["number"] != number and p["base"]["ref"] == base_ref})
    with ThreadPoolExecutor(max_workers=3) as pool:
        return {n: hits for n, hits in pool.map(inspect, others) if hits}


def report(number, ci_only=False):
    path = f"pulls/{number}"
    pr = api(path)[0]
    initial = snapshot(pr, number)
    if initial.state != "open":
        raise ValueError("A PR já não está aberta.")
    sha = initial.head
    overlaps = reviews = None
    names = set()
    if not ci_only:
        files = list(rows(path + "/files"))
        if len(files) != pr["changed_files"]:
            raise ValueError("Lista de ficheiros incompleta.")
        names = {f[k] for f in files for k in ("filename", "previous_filename") if k in f}
        overlaps = find_overlaps(number, initial.target, names)
        reviews = [dict(kind=(r["user"] or {}).get("type"), login=(r["user"] or {}).get("login"), state=r["state"],
                        current=r["commit_id"] == sha, url=r["html_url"])
                   for r in rows(path + "/reviews")]
    statuses = local_statuses(sha)
    runs = []
    for run in rows(f"actions/runs?head_sha={sha}", "workflow_runs"):
        if run["head_sha"] != sha:
            continue
        jobs = [job_info(j) for j in rows(
            f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs", "jobs")]
        jobs.sort(key=lambda j: (j["seconds"] is None, -(j["seconds"] or 0)))
        runs.append(dict(workflow=run["workflow_id"], name=run["name"], event=run["event"], url=run["html_url"],
                         attempt=run["run_attempt"], status=run["status"],
                         result=run["conclusion"], jobs=jobs))
    final = api(path)[0]
    if snapshot(final, number) != initial or final["draft"] != pr["draft"]:
        raise ValueError("A base, o HEAD ou o estado mudou. Repete a consulta.")
    return dict(repo=REPO, pr=number, paths=sorted(names), author=(pr.get("user") or {}).get("login"),
                url=pr["html_url"], branch=initial.branch,
                head=sha, base=initial.base, draft=pr["draft"], overlaps=overlaps,
                statuses=statuses, reviews=reviews, actions=runs, guidance="Conferir a matriz Windows/Linux e a prova de aceitação por SHA.")


def compare(before, after):
    """Comparação indicativa entre duas recolhas da mesma PR e base."""
    if any(before[k] != after[k] for k in ("repo", "pr", "base")):
        raise ValueError("Repositório, PR ou base diferente.")
    if before["head"] == after["head"]:
        raise ValueError("O HEAD não mudou.")

    def index(data):
        result = {}
        for run in data["actions"]:
            for job in run["jobs"]:
                key = (run["workflow"], run["event"], job["name"], tuple(job["labels"]))
                valid = (run["result"] == job["result"] == "success"
                         and run["attempt"] == 1 and job["labels"] and key not in result)
                result[key] = job["seconds"] if valid else None
        return result

    old, new = index(before), index(after)
    changes = []
    for key in old.keys() & new.keys():
        a, b = old[key], new[key]
        if a is None or b is None or a <= 0:
            continue
        changes.append(dict(workflow=key[0], event=key[1], job=key[2], labels=key[3],
                            before=a, after=b, delta_seconds=b-a,
                            delta_percent=round(100 * (b-a) / a, 2)))
    return sorted(changes, key=lambda x: (-x["delta_seconds"], x["job"], x["workflow"],
                                          x["event"], x["labels"]))


ROADMAP = "docs/operational-roadmap.md"


def local_elapsed(entries):
    # Nunca usar o tempo em fila ou misturar tentativas.
    if not entries or entries[0]["state"] != "success":
        return None
    end = entries[0].get("created_at")
    for event in entries[1:]:
        description = status_description(event).casefold()
        if event["state"] != "pending" or "em fila" in description or "rascunho" in description:
            break
        if "em execucao" in description or "em execução" in description:
            start = event.get("created_at")
            if start and end:
                seconds = (status_time(end) - status_time(start)).total_seconds()
                return seconds if seconds >= 0 else None
    return None


def inspect_diff(data):
    if git("rev-parse", "HEAD") != data["head"]:
        return "checkout_desatualizado"
    try:
        git("diff", "--no-ext-diff", "--check", data["base"] + "..." + data["head"])
    except subprocess.CalledProcessError as error:
        return "verificar_diff" if error.returncode == 2 else "base_indisponivel"
    return "sem_erros_de_espacos"


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True,
                          encoding="utf-8", timeout=60).stdout.strip()


def active_pr():
    branch = git("branch", "--show-current")
    if not branch:
        raise ValueError("HEAD destacado. Indica a PR.")
    candidates = [p["number"] for p in rows("pulls?state=open")
                  if p["head"]["ref"] == branch and
                  (p["head"]["repo"] or {}).get("full_name") == REPO]
    if len(candidates) != 1:
        raise ValueError("Sem PR única nesta branch. Consulta o roadmap e indica a PR.")
    return candidates[0]


def review_snapshot(data):
    # Auditoria mecânica. Nenhum resultado equivale a uma aprovação.
    reviews = {}
    author = data.get("author")
    for item in data["reviews"]:
        login = item["login"]
        if (not author or not login or login.casefold() == author.casefold()
                or login.endswith("[bot]") or item.get("kind") != "User"):
            continue
        if item["state"] in ("APPROVED", "CHANGES_REQUESTED", "DISMISSED"):
            reviews[login.casefold()] = item
    failures = {name for name, info in data["statuses"].items()
                if info["state"] in ("failure", "error")}
    pending = {name for name, info in data["statuses"].items()
               if info["state"] not in ("failure", "error", "success")}
    slow = []
    for run in data["actions"]:
        key = f'{run["workflow"]}/{run["event"]}'
        if run["status"] != "completed":
            pending.add(key)
        elif run["result"] not in ("success", "skipped", "neutral"):
            failures.add(key)
        for job in run["jobs"]:
            if job["result"] == "failure":
                failures.add(key + "/" + job["name"])
            if job["seconds"] is not None:
                slow.append((job["seconds"], key, job["name"]))
    return dict(failures=sorted(failures), pending=sorted(pending),
                reviewers=sorted(k for k, v in reviews.items()
                                 if v["current"] and v["state"] == "APPROVED"),
                changes_requested=sorted(k for k, v in reviews.items()
                                         if v["state"] == "CHANGES_REQUESTED"),
                longest=sorted(slow, reverse=True)[:5])


def remember(db, data, owner=None, release=False, note=None, now=None):
    now = int(time.time()) if now is None else now
    key = (REPO, data["pr"])
    head = data["head"]
    progress = local_progress(data["statuses"], now, draft=data["draft"])
    audit = review_snapshot(data)
    if owner is not None and not owner.strip():
        raise ValueError("Identificador de sessão vazio.")
    if (release or note is not None) and not owner:
        raise ValueError("Indica --agent para registar uma nota ou libertar a reserva.")
    if note is not None and (not note.strip() or len(note) > 500):
        raise ValueError("Nota inválida. Usa entre 1 e 500 caracteres.")
    with db:
        db.execute("BEGIN IMMEDIATE")
        db.execute("""CREATE TABLE IF NOT EXISTS checkpoints(
            repo TEXT, pr INTEGER, head TEXT, base TEXT, observed INTEGER,
            payload TEXT, PRIMARY KEY(repo,pr,head,base))""")
        db.execute("""CREATE TABLE IF NOT EXISTS leases(
            repo TEXT, pr INTEGER, owner TEXT, expires INTEGER, paths TEXT,
            PRIMARY KEY(repo,pr))""")
        db.execute("""CREATE TABLE IF NOT EXISTS lessons(
            repo TEXT, pr INTEGER, head TEXT, reason TEXT, note TEXT,
            PRIMARY KEY(repo,pr,head,reason))""")
        db.execute("DELETE FROM leases WHERE expires <= ?", (now,))
        if release:
            if not db.execute("DELETE FROM leases WHERE repo=? AND pr=? AND owner=?",
                              (*key, owner)).rowcount:
                raise ValueError("A sessão não tem esta reserva.")
        paths = set(data["paths"])
        conflicts = []
        for n, agent, expiry, reserved in db.execute(
                "SELECT pr,owner,expires,paths FROM leases WHERE repo=?", (REPO,)):
            common = sorted(paths.intersection(json.loads(reserved)))
            if (n == key[1] or common) and (agent != owner or n != key[1]):
                conflicts.append(dict(pr=n, agent=agent, expires=expiry, paths=common))
        if owner and not release:
            if conflicts:
                raise ValueError(f"Reserva local em conflito: {conflicts}")
            db.execute("INSERT OR REPLACE INTO leases VALUES(?,?,?,?,?)",
                       (*key, owner, now + 3600, json.dumps(sorted(paths))))
        prior = db.execute("""SELECT payload FROM checkpoints WHERE repo=? AND pr=?
            AND head<>? AND base=? ORDER BY observed DESC,rowid DESC LIMIT 1""",
                           (*key, head, data["base"])).fetchone()
        changes = compare(json.loads(prior[0]), data) if prior else []
        alerts = [c for c in changes if c["delta_percent"] >= 10 and c["delta_seconds"] >= 2]
        reasons = audit["failures"] + ["tempo/" + str(c["workflow"]) + "/" + c["job"]
                                       for c in alerts]
        for reason in reasons:
            db.execute("INSERT OR IGNORE INTO lessons VALUES(?,?,?,?,NULL)",
                       (*key, head, reason))
        if note is not None:
            db.execute("INSERT OR REPLACE INTO lessons VALUES(?,?,?,?,?)",
                       (*key, head, "nota", note))
        history = db.execute("""SELECT reason,count(DISTINCT head) FROM lessons
            WHERE repo=? AND pr=? AND reason<>'nota' GROUP BY reason ORDER BY 2 DESC,1""",
                             key).fetchall()
        notes = db.execute("""SELECT head,note FROM lessons WHERE repo=? AND pr=?
            AND note IS NOT NULL ORDER BY rowid DESC LIMIT 5""", key).fetchall()
        compact = {k: data[k] for k in ("repo", "pr", "base", "head", "actions", "statuses")}
        db.execute("INSERT OR REPLACE INTO checkpoints VALUES(?,?,?,?,?,?)",
                   (*key, head, data["base"], now, json.dumps(compact)))
        db.execute("""DELETE FROM checkpoints WHERE rowid IN (SELECT rowid FROM checkpoints
            WHERE repo=? AND pr=? ORDER BY observed DESC,rowid DESC LIMIT -1 OFFSET 20)""", key)
    recurring = [reason for reason, count in history if count > 1 and reason in reasons]
    checks = [
        (conflicts or data["overlaps"], "Coordenar ficheiros em comum antes de editar"),
        (recurring, "Falha recorrente em vários SHA. Rever notas e reproduzir: " + ", ".join(recurring)),
        (audit["failures"], "Reproduzir a falha e acrescentar uma regressão"),
        (audit["changes_requested"], "Resolver pedidos de alteração"),
        (data["draft"], "Verificar critérios para sair de rascunho"),
        (any(p["check_runner"] for p in progress.values()),
         "Verificar executor local sem atualização há pelo menos 30 minutos"),
        (audit["pending"], "Aguardar CI do SHA atual"),
        (alerts, "Repetir medições e investigar a regressão"),
        (not audit["reviewers"], "Obter revisão independente do SHA atual"),
    ]
    return dict(recurring=recurring, local=progress, audit=audit, conflicts=conflicts, notes=notes, failures_by_head=history,
                changes=changes, alerts=alerts, roadmap=ROADMAP,
                next_step=next((msg for condition, msg in checks if condition),
                               "Validar critérios e aprovações do projeto"))


def local_progress(statuses: dict, now: float, *, draft: bool = False) -> dict:
    progress = {}
    for platform in ("linux", "windows"):
        item = statuses.get("ci-local/" + platform, dict(state="missing"))
        state = item["state"]
        if state not in ("missing", "pending", "success", "failure", "error"):
            raise ValueError("Estado de CI inválido.")
        message = status_description(item)
        stamp = item.get("updated_at")
        age = None if stamp is None else max(0, int(now - status_time(stamp).timestamp()))
        if state == "pending" and "em fila" in message.casefold():
            state = "queued"
        waiting = draft is True and state == "pending" and message in DRAFT_WAITS[platform]
        progress[platform] = dict(state=state, description=message, age_seconds=age,
                                  waiting_for_ready=waiting,
                                  check_runner=not waiting and state in ("pending", "queued")
                                  and age is not None and age >= RUNNER_WARNING_SECONDS)
    return progress


def watch_local(number, minutes):
    # Consultar apenas estados locais. Nunca publicar estados nem reiniciar executores.
    path = f"pulls/{number}"
    stop = time.monotonic() + 60 * minutes
    initial = snapshot(api(path)[0], number)
    if initial.state != "open":
        raise ValueError("A PR já não está aberta.")
    while True:
        statuses = local_statuses(initial.head)
        current = api(path)[0]
        if snapshot(current, number) != initial:
            raise ValueError("PR alterada. Repetir para o novo SHA ou base.")
        progress = local_progress(statuses, time.time(), draft=current["draft"])
        print(json.dumps(dict(pr=number, head=initial.head, platforms=progress)), flush=True)
        states = {item["state"] for item in progress.values()}
        if states.intersection(("failure", "error")):
            return 1
        if states == {"success"}:
            return 0
        remaining = stop - time.monotonic()
        if remaining <= 0:
            return 2
        time.sleep(min(60, remaining))


def batch_review():
    """Triagem partilhada pelo GitHub. Não atribui trabalho nem aprova PRs."""
    def inventory():
        pulls = {}
        for pr in rows("pulls?state=open"):
            number = pr["number"]
            version = snapshot(pr, number)
            if version.state != "open" or number in pulls:
                raise ValueError("Inventário de PRs inconsistente. Repetir a triagem.")
            pulls[number] = version, pr["draft"], sorted(a["login"] for a in pr["assignees"])
        return pulls

    initial = inventory()

    def inspect(number):
        version, draft, owners = initial[number]
        files = list(rows(f"pulls/{number}/files"))
        if len(files) >= 3000 and api(f"pulls/{number}")[0]["changed_files"] != len(files):
            raise ValueError(f"Lista incompleta na PR #{number}")
        paths = {f[key] for f in files for key in ("filename", "previous_filename") if key in f}
        tests = sorted(f["filename"] for f in files if f.get("additions", 0) > 0
                       and any(token in ("/" + f["filename"].lower())
                               for token in ("/tests/", "/test/", "/test_", ".test.", ".spec.", "_test.")))
        progress = local_progress(local_statuses(version.head), time.time(), draft=draft)
        states = {p["state"] for p in progress.values()}
        failed = bool(states & {"failure", "error"})
        delayed = any(p["check_runner"] for p in progress.values())
        priority = 0 if failed else 1 if delayed else 2 if states != {"success"} else 3
        return dict(pr=number, head=version.head, base=version.target, draft=draft, owners=owners,
                    local=progress, priority=priority, test_files_with_additions=tests,
                    overlaps={}), paths

    index = {}
    reports = {}
    with ThreadPoolExecutor(max_workers=3) as pool:
        for report_row, paths in pool.map(inspect, sorted(initial)):
            number = report_row["pr"]
            reports[number] = report_row
            for path in sorted(paths):
                peers = index.setdefault((report_row["base"], path), [])
                for peer in peers:
                    reports[peer]["overlaps"].setdefault(number, []).append(path)
                    report_row["overlaps"].setdefault(peer, []).append(path)
                peers.append(number)
    if initial != inventory():
        raise ValueError("A lista de PRs mudou. Repetir a triagem.")
    return sorted(reports.values(), key=lambda row: (row["priority"], row["pr"]))


def pull_fixture(*, number=1, head="a" * 40, branch="fix", draft=False, source=REPO, target=REPO, **fields):
    return dict(number=number, head=dict(sha=head, ref=branch, repo=dict(full_name=source)),
                base=dict(sha="b" * 40, ref="main", repo=dict(full_name=target)),
                state="open", draft=draft, **fields)


class BatchTests(unittest.TestCase):
    def test_confirmed_draft_wait_is_pending_without_a_stalled_runner_warning(self):
        from unittest.mock import patch
        pr = pull_fixture(number=1, draft=True, assignees=[])
        files = {"pulls?state=open": [pr], "pulls/1/files": []}
        notices = {
            "linux": "PC local · Docker Linux · 2/3 · Rascunho: testes rápidos passaram. Os completos correm quando o PR estiver pronto",
            "windows": "PC local · VM Windows Server 2025 · Rascunho, corre quando o PR estiver pronto · Rust MSVC, Node, identidade e recursos",
        }
        statuses = {"ci-local/" + key: dict(state="pending", updated_at="1970-01-01T00:00:00Z",
                                            description=message) for key, message in notices.items()}
        with patch(__name__ + ".rows", side_effect=files.__getitem__), \
                patch(__name__ + ".local_statuses", return_value=statuses), patch("time.time", return_value=3600):
            report_row, = batch_review()
            self.assertEqual(report_row["priority"], 2)
            for key, message in notices.items():
                self.assertEqual(report_row["local"][key],
                                 dict(state="pending", description=message, age_seconds=3600,
                                      waiting_for_ready=True, check_runner=False))
            pr["draft"] = False
            ready, = batch_review()
            self.assertEqual(ready["priority"], 1)
            self.assertTrue(all(result["check_runner"] for result in ready["local"].values()))
            pr["draft"] = True
            statuses["ci-local/linux"]["description"] = "Em fila"
            queued, = batch_review()
            self.assertEqual(queued["priority"], 1)
            self.assertEqual(queued["local"]["linux"]["state"], "queued")
            statuses["ci-local/linux"]["state"] = "failure"
            failed, = batch_review()
            self.assertEqual(failed["priority"], 0)

    def test_shared_inventory(self):
        from unittest.mock import patch
        prs = [pull_fixture(number=n, head=str(n) * 40, branch=f"fix-{n}",
                            assignees=[dict(login="Ana")]) for n in (1, 2)]
        fixtures = {"pulls?state=open": prs,
                    "pulls/1/files": [dict(filename="new", previous_filename="old")],
                    "pulls/2/files": [dict(filename="old"), dict(filename="a.test.js", additions=1)]}
        with patch(__name__ + ".rows", side_effect=fixtures.__getitem__) as calls, \
                patch(__name__ + ".local_statuses", side_effect=lambda sha: {
                    "ci-local/linux": dict(state="failure" if sha == "2" * 40 else "success")}):
            first, second = batch_review()
            self.assertEqual(calls.call_count, 4)
            self.assertEqual(first["pr"], 2)
            self.assertEqual(first["owners"], ["Ana"])
            self.assertEqual(first["test_files_with_additions"], ["a.test.js"])
            self.assertEqual(first["overlaps"], {1: ["old"]})
            self.assertEqual(second["overlaps"], {2: ["old"]})

    def test_changed_inventory(self):
        from unittest.mock import patch
        with patch(__name__ + ".rows", side_effect=[[], [pull_fixture(number=1, assignees=[])]]):
            with self.assertRaises(ValueError):
                batch_review()

    def test_duplicate_pull_across_pages_stops_the_inventory(self):
        from unittest.mock import patch
        pr = pull_fixture(assignees=[])
        pages = {"pulls?state=open": [pr, pr], "pulls/1/files": []}
        with patch(__name__ + ".rows", side_effect=pages.__getitem__), \
                patch(__name__ + ".local_statuses", return_value={}) as statuses:
            with self.assertRaises(ValueError):
                batch_review()
            statuses.assert_not_called()


class WatchTests(unittest.TestCase):
    def test_incomplete_identity_is_rejected_before_fetching_statuses(self):
        from unittest.mock import patch
        for pr in (pull_fixture(head="abc"), pull_fixture(head="0" * 40),
                   pull_fixture(branch=" "), pull_fixture(draft="false"), pull_fixture(number=True),
                   pull_fixture(number=2), pull_fixture(target="other/repo"), pull_fixture(source=None)):
            with self.subTest(pr), patch(__name__ + ".api", return_value=[pr]), \
                    patch(__name__ + ".local_statuses", return_value={}) as statuses, \
                    patch("builtins.print"):
                with self.assertRaises(ValueError):
                    watch_local(1, 0)
                statuses.assert_not_called()

    def test_unknown_draft_reason_does_not_hide_delays_or_change_results(self):
        message = "Rascunho, corre quando o PR estiver pronto"
        item = dict(updated_at="1970-01-01T00:00:00Z")
        for state, reason, expected in (("pending", message + " · erro", True),
                                        ("pending", None, True), ("failure", message, False),
                                        ("success", message, False), ("error", message, False)):
            with self.subTest(state=state, reason=reason):
                statuses = {"ci-local/windows": dict(item, state=state, description=reason)}
                windows = local_progress(statuses, 1800, draft=True)["windows"]
                self.assertEqual(windows["state"], state)
                self.assertFalse(windows["waiting_for_ready"])
                self.assertEqual(windows["check_runner"], expected)

        linux = local_progress({"ci-local/linux": dict(item, state="pending", description=message)},
                               1800, draft=True)["linux"]
        self.assertTrue(linux["check_runner"])
        self.assertFalse(linux["waiting_for_ready"])

    def test_draft_message_never_turns_a_pending_check_into_a_pass(self):
        from unittest.mock import patch
        pr = pull_fixture(draft=True)
        item = dict(state="pending", updated_at="1970-01-01T00:00:00Z",
                    description="Rascunho, corre quando o PR estiver pronto")
        statuses = {"ci-local/linux": dict(state="success"), "ci-local/windows": item}
        with patch(__name__ + ".api", return_value=[pr]) as api_call, \
                patch(__name__ + ".local_statuses", return_value=statuses), patch("builtins.print") as output:
            self.assertEqual(watch_local(1, 0), 2)
            windows = json.loads(output.call_args.args[0])["platforms"]["windows"]
            self.assertEqual(windows["state"], "pending")
            self.assertFalse(windows["check_runner"])
            self.assertTrue(windows["waiting_for_ready"])
            api_call.side_effect = [[pr], [dict(pr, draft=False)]]
            self.assertEqual(watch_local(1, 0), 2)
            changed = json.loads(output.call_args.args[0])["platforms"]["windows"]
            self.assertFalse(changed["waiting_for_ready"])
            self.assertTrue(changed["check_runner"])

    def test_watcher_stops_if_the_destination_changes_at_the_same_commit(self):
        from unittest.mock import patch
        pr = pull_fixture()
        success = {"ci-local/" + key: dict(state="success") for key in ("linux", "windows")}
        with patch(__name__ + ".local_statuses", return_value=success), patch("builtins.print") as output:
            for key in ("head", "base"):
                moved = {**pr, key: dict(pr[key], ref="other")}
                with self.subTest(key), patch(__name__ + ".api", side_effect=[[pr], [moved]]), \
                        self.assertRaises(ValueError):
                    watch_local(1, 0)
                output.assert_not_called()
            with patch(__name__ + ".api", side_effect=[[pr], [pull_fixture(source="other/fork")]]), \
                    self.assertRaises(ValueError):
                watch_local(1, 0)
            output.assert_not_called()

    def test_queue(self):
        item = dict(state="pending", updated_at="1970-01-01T00:00:00Z", description="Em fila")
        result = local_progress({"ci-local/windows": item, "ci-local/linux": dict(state="missing")}, 1800)
        self.assertEqual(result["windows"]["state"], "queued")
        self.assertTrue(result["windows"]["check_runner"])
        self.assertFalse(result["linux"]["check_runner"])

    def test_terminal(self):
        from unittest.mock import patch
        pr = pull_fixture()
        with patch(__name__ + ".api", return_value=[pr]) as api_call, \
                patch(__name__ + ".local_statuses") as statuses, patch("builtins.print"):
            for state, code in [("failure", 1), ("success", 0), ("pending", 2), ("missing", 2)]:
                statuses.return_value = {"ci-local/windows": dict(state=state),
                                         "ci-local/linux": dict(state="success")}
                self.assertEqual(watch_local(1, 0), code)
            api_call.side_effect = [[pr], [pull_fixture(head="c" * 40)]]
            with self.assertRaises(ValueError):
                watch_local(1, 0)


class ResumeTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.data = dict(repo=REPO, pr=7, head="abc", base="base", paths=["a"],
                         actions=[], author="dev", reviews=[], overlaps={}, draft=False,
                         statuses={"ci-local/linux": dict(state="failure")})

    def test_resume_keeps_an_explicit_draft_wait_pending(self):
        windows = dict(state="pending", description="Rascunho, corre quando o PR estiver pronto",
                       updated_at="1970-01-01T00:00:00Z")
        data = dict(self.data, draft=True, statuses={"ci-local/windows": windows})
        record = remember(self.db, data, now=1800)
        self.assertIn("ci-local/windows", record["audit"]["pending"])
        self.assertTrue(record["local"]["windows"]["waiting_for_ready"])
        self.assertFalse(record["local"]["windows"]["check_runner"])
        self.assertEqual(record["next_step"], "Verificar critérios para sair de rascunho")

    def test_invalid_status_cannot_write_a_checkpoint_or_renew_a_lease(self):
        remember(self.db, self.data, "dev", now=1)
        for invalid in (dict(description=True), dict(updated_at=3), dict(updated_at="bad"),
                        dict(updated_at="2026-01-01T00:00:00"), dict(state="pending?")):
            with self.subTest(invalid):
                item = dict({"state": "pending"}, **invalid)
                data = dict(self.data, head="new", statuses={"ci-local/linux": item})
                changes = self.db.total_changes
                with self.assertRaises(ValueError):
                    remember(self.db, data, "dev", now=2)
                self.assertEqual(self.db.total_changes, changes)

    def test_persistence(self):
        remember(self.db, self.data, "dev", note="Repetir teste", now=1)
        result = remember(self.db, self.data, now=2)
        self.assertEqual(result["failures_by_head"], [("ci-local/linux", 1)])
        self.assertEqual(result["notes"][0][1], "Repetir teste")
        self.data["head"] = "def"
        self.assertEqual(remember(self.db, self.data, now=3)["failures_by_head"][0][1], 2)

    def test_recurring(self):
        remember(self.db, self.data)
        again = dict(self.data, head="abc2")
        self.assertEqual(remember(self.db, again)["recurring"], ["ci-local/linux"])
        again["statuses"] = {"ci-local/linux": dict(state="success")}
        self.assertFalse(remember(self.db, again)["recurring"])

    def test_conflict(self):
        remember(self.db, self.data, "one", now=0)
        with self.assertRaises(ValueError):
            remember(self.db, dict(self.data, pr=8), "two", now=10)
        with self.assertRaises(ValueError):
            remember(self.db, self.data, "two", release=True, now=10)
        remember(self.db, self.data, "two", now=3601)
        remember(self.db, self.data, "two", release=True, now=3602)

    def test_review(self):
        item = dict(login="dev", state="APPROVED", current=True, kind="User")
        self.data["reviews"] = [item, dict(item, login="bot", kind="Bot"),
                                dict(item, login="old", current=False), dict(item, login="Ana")]
        self.assertEqual(review_snapshot(self.data)["reviewers"], ["ana"])
        self.data["reviews"].append(dict(item, login="Ana", state="DISMISSED"))
        self.assertFalse(review_snapshot(self.data)["reviewers"])

    def test_duration(self):
        end = dict(state="success", created_at="2026-01-01T10:01:00Z")
        start = dict(state="pending", created_at="2026-01-01T10:00:00Z", description="Em execucao")
        self.assertEqual(local_elapsed([end, start]), 60)
        self.assertIsNone(local_elapsed([end, dict(start, description="Em fila"), start]))

    def test_regression(self):
        job = dict(name="build", labels=["linux"], result="success", seconds=20)
        run = dict(workflow=1, event="push", result="success", status="completed",
                   attempt=1, jobs=[job])
        self.data["actions"] = [run]
        remember(self.db, self.data)
        job["seconds"] = 25
        self.data["head"] = "new"
        self.assertEqual(remember(self.db, self.data)["alerts"][0]["delta_percent"], 25)
        self.assertFalse(remember(self.db, dict(self.data, base="other"))["changes"])


class Tests(unittest.TestCase):
    def test_comparison(self):
        job = dict(name="build", labels=["linux"], result="success", seconds=20)
        run = dict(workflow=1, event="pull_request", result="success", attempt=1, jobs=[job])
        old = dict(repo=REPO, pr=1, base="base", head="a", actions=[run])
        new = dict(old, head="b", actions=[dict(run, jobs=[dict(job, seconds=25)])])
        self.assertEqual(compare(old, new)[0]["delta_percent"], 25)
        for change in (dict(attempt=2), dict(result="failure"), dict(event="push"),
                       dict(jobs=[dict(job, labels=["windows"])]), dict(jobs=[job, job])):
            self.assertEqual(compare(old, dict(new, actions=[dict(run, **change)])), [])
        with self.assertRaises(ValueError):
            compare(old, dict(new, base="changed"))

    def test_statuses(self):
        from unittest.mock import patch

        history = [[dict(context="ci-local/linux", state="failure")],
                   [dict(context="CI-LOCAL/Linux", state="success")]]
        with patch(__name__ + ".api", return_value=history) as get:
            statuses = local_statuses("abc")
            get.assert_called_once_with("commits/abc/statuses?per_page=100")
            self.assertEqual(statuses["ci-local/linux"]["state"], "failure")
            self.assertEqual(statuses["ci-local/windows"]["state"], "missing")

    def test_draft_reason(self):
        from unittest.mock import patch

        reason = "Rascunho, corre quando o PR estiver pronto"
        history = [[dict(context="ci-local/windows", state="pending", description=reason)],
                   [dict(context="ci-local/windows", state="success", description="Anterior")]]
        with patch(__name__ + ".api", return_value=history):
            statuses = local_statuses("abc")
            self.assertEqual(statuses["ci-local/windows"]["description"], reason)
            self.assertEqual(statuses["ci-local/windows"]["state"], "pending")
            self.assertIsNone(statuses["ci-local/linux"]["description"])

    def test_ci_only(self):
        from unittest.mock import patch

        pr = pull_fixture(html_url="url", draft=True)
        sha = pr["head"]["sha"]
        data = {
            "pulls/1": [pr],
            f"commits/{sha}/statuses?per_page=100": [[dict(context="ci-local/linux", state="pending")]],
            f"actions/runs?head_sha={sha}&per_page=100": [dict(workflow_runs=[])],
        }
        with patch(__name__ + ".api", side_effect=data.__getitem__) as get:
            result = report(1, ci_only=True)
            self.assertEqual(get.call_count, 4)
            self.assertIsNone(result["overlaps"])
            self.assertIsNone(result["reviews"])
            self.assertEqual(result["statuses"]["ci-local/linux"]["state"], "pending")

    def test_truncated_peer(self):
        from unittest.mock import patch

        data = {
            "pulls?state=open&per_page=100": [[dict(number=2, base=dict(ref="main"))]],
            "pulls/2/files?per_page=100": [[dict(filename="x")] * 3000],
            "pulls/2": [dict(changed_files=3001)],
        }
        with patch(__name__ + ".api", side_effect=data.__getitem__):
            with self.assertRaisesRegex(ValueError, "incompleta"):
                find_overlaps(1, "main", {"x"})

    def test_pages(self):
        self.assertEqual(pages(' [1]\n[2] '), [[1], [2]])
        self.assertEqual(pages('{}{}'), [{}, {}])
        with self.assertRaises(ValueError):
            pages("  ")

    def test_times(self):
        job = dict(name="CI", status="in_progress", conclusion=None, html_url="url")
        self.assertIsNone(job_info(job)["seconds"])
        job.update(started_at="2026-01-01T23:59:50Z", completed_at="2026-01-02T00:00:05Z")
        self.assertEqual(job_info(job)["seconds"], 15)

    def test_failure_and_order(self):
        from unittest.mock import patch

        pr = pull_fixture(changed_files=0, html_url="url")
        sha = pr["head"]["sha"]
        run = dict(workflow_id=1, id=9, head_sha=sha, run_attempt=2, name="CI", event="pull_request",
                   status="completed", conclusion="failure", html_url="url")
        job = dict(name="linux", status="completed", conclusion="failure", html_url="url",
                   started_at="2026-01-01T10:00:00Z", completed_at="2026-01-01T10:01:00Z")
        data = {
            "pulls/1": [pr],
            f"commits/{sha}/statuses?per_page=100": [[]],
            "pulls/1/files?per_page=100": [[]],
            "pulls?state=open&per_page=100": [[]],
            "pulls/1/reviews?per_page=100": [[]],
            f"actions/runs?head_sha={sha}&per_page=100": [dict(workflow_runs=[run])],
            "actions/runs/9/attempts/2/jobs?per_page=100": [
                dict(jobs=[dict(job, name="win", completed_at=None)]), dict(jobs=[job])],
        }
        with patch(__name__ + ".api", side_effect=data.__getitem__):
            jobs = report(1)["actions"][0]["jobs"]
            self.assertEqual([j["seconds"] for j in jobs], [60, None])
            self.assertEqual(jobs[0]["result"], "failure")

    def test_snapshot(self):
        from unittest.mock import patch

        pr = pull_fixture(number=1, changed_files=1, html_url="url", draft=True)
        sha = pr["head"]["sha"]
        data = {
            "pulls/1": [pr],
            f"commits/{sha}/statuses?per_page=100": [[]],
            "pulls/1/files?per_page=100": [[dict(filename="new", previous_filename="old")]],
            "pulls?state=open&per_page=100": [[pr], [dict(pr, number=2)]],
            "pulls/2/files?per_page=100": [[dict(filename="old")]],
            "pulls/1/reviews?per_page=100": [[dict(user=None, state="APPROVED",
                                                  commit_id="old", html_url="url")]],
            f"actions/runs?head_sha={sha}&per_page=100": [dict(workflow_runs=[dict(head_sha="z")])],
        }
        with patch(__name__ + ".api", side_effect=data.__getitem__):
            result = report(1)
            self.assertEqual(result["overlaps"], {2: ["old"]})
            self.assertFalse(result["reviews"][0]["current"])
            self.assertEqual(result["actions"], [])
            data["pulls/1"] = [dict(pr, changed_files=2)]
            with self.assertRaisesRegex(ValueError, "incompleta"):
                report(1)
        reads = iter([[pr], [dict(pr, head=dict(pr["head"], sha="c" * 40))]])
        with patch(__name__ + ".api", side_effect=lambda p: next(reads) if p == "pulls/1"
                   else data[p]):
            with self.assertRaisesRegex(ValueError, "HEAD"):
                report(1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pr", nargs="?", type=int)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--ci-only", action="store_true")
    parser.add_argument("--watch-local", type=int, metavar="MIN",
                        help="Monitorizar ci-local por SHA. 0 sucesso, 1 falha, 2 tempo esgotado.")
    parser.add_argument("--resume", action="store_true")
    parser.add_argument("--agent")
    parser.add_argument("--note")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--review-open", action="store_true",
                        help="Triagem das PRs abertas por falha, demora, pendência e sucesso local.")
    args = parser.parse_args()
    if args.self_test:
        unittest.main(argv=[sys.argv[0]])
    if args.resume and args.ci_only:
        parser.error("--resume exige relatório completo.")
    if not args.resume and (args.agent is not None or args.release or args.note is not None):
        parser.error("Indica --resume.")
    try:
        if args.review_open:
            if args.pr is not None or args.resume or args.ci_only or args.baseline or args.watch_local is not None:
                parser.error("Usar --review-open isoladamente.")
            print(json.dumps(batch_review(), indent=2))
            sys.exit(0)
        if args.resume and args.pr is None:
            args.pr = active_pr()
        if not args.pr or args.pr < 1:
            parser.error("Indica o número da PR.")
        if args.watch_local is not None:
            if args.watch_local < 0 or args.baseline or args.ci_only or args.resume:
                parser.error("Usar PR --watch-local MIN isoladamente, com MIN >= 0.")
            sys.exit(watch_local(args.pr, args.watch_local))
        result = report(args.pr, ci_only=args.ci_only)
        if args.baseline:
            previous = json.loads(args.baseline.read_text(encoding="utf-8-sig"))
            result["changes"] = compare(previous, result)
            result["previous_head"] = previous["head"]
        if args.resume:
            folder = Path(git("rev-parse", "--path-format=absolute", "--git-common-dir"))
            check = inspect_diff(result)
            if args.agent and check == "checkout_desatualizado" and (not args.release or args.note):
                raise ValueError("Atualiza o HEAD antes de reservar ou anotar.")
            with contextlib.closing(sqlite3.connect(folder / "ci_handoff.sqlite3", timeout=10)) as db:
                result["continuity"] = remember(db, result, args.agent, args.release, args.note)
            result["continuity"]["diff_check"] = check
        print(json.dumps(result, indent=2))
    except (sqlite3.Error, OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, IndexError) as exc:
        print(f"Relatório indisponível. Verifica gh, permissões e dados. {exc}", file=sys.stderr)
        sys.exit(3 if args.watch_local is not None else 1)

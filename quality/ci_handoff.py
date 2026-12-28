"""Retomar uma PR sem alterar o GitHub. Python 3.10+ e gh autenticado.

python3 quality/ci_handoff.py PR > atual.json
python3 quality/ci_handoff.py PR --ci-only
Modo rápido omite revisões e sobreposições (null). missing indica ausência de prova.
python3 quality/ci_handoff.py PR --baseline anterior.json > atual.json
Variação positiva indica mais tempo. Sem pares comparáveis, changes fica vazio.
python3 quality/ci_handoff.py --self-test

Conferir a matriz Windows/Linux e a prova de aceitação por SHA.
O relatório é informativo. Não substitui revisão, aprovação ou CI obrigatório.
Os tempos são por tarefa da última tentativa, não o tempo total do pipeline.
"""

from concurrent.futures import ThreadPoolExecutor
import argparse
import json
import subprocess
import sys
from pathlib import Path
import unittest
from datetime import datetime

REPO = "croquete1/ApolloOffice"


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


def snapshot(pr):
    return pr["head"]["sha"], pr["base"]["sha"], pr["state"]


def local_statuses(sha):
    # A API devolve primeiro os estados mais recentes de cada contexto.
    latest = {}
    for item in rows(f"commits/{sha}/statuses"):
        context = item["context"].casefold()
        latest.setdefault(context, dict(state=item["state"], url=item.get("target_url"),
                                        description=item.get("description"),
                                        updated_at=item.get("updated_at")))
    for platform in ("linux", "windows"):
        latest.setdefault("ci-local/" + platform, dict(state="missing", url=None, description=None, updated_at=None))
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
    sha, base, state = snapshot(pr)
    if state != "open":
        raise ValueError("A PR já não está aberta.")
    overlaps = reviews = None
    if not ci_only:
        files = list(rows(path + "/files"))
        if len(files) != pr["changed_files"]:
            raise ValueError("Lista de ficheiros incompleta.")
        names = {f[k] for f in files for k in ("filename", "previous_filename") if k in f}
        overlaps = find_overlaps(number, pr["base"]["ref"], names)
        reviews = [dict(login=(r["user"] or {}).get("login"), state=r["state"],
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
    if (snapshot(final) != snapshot(pr) or final["draft"] != pr["draft"]
            or final["base"]["ref"] != pr["base"]["ref"]):
        raise ValueError("A base, o HEAD ou o estado mudou. Repete a consulta.")
    return dict(repo=REPO, pr=number, url=pr["html_url"], branch=pr["head"]["ref"],
                head=sha, base=base, draft=pr["draft"], overlaps=overlaps,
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

        pr = dict(head=dict(sha="a", ref="fix"), base=dict(sha="b", ref="main"),
                  state="open", html_url="url", draft=True)
        data = {
            "pulls/1": [pr],
            "commits/a/statuses?per_page=100": [[dict(context="ci-local/linux", state="pending")]],
            "actions/runs?head_sha=a&per_page=100": [dict(workflow_runs=[])],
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

        pr = dict(head=dict(sha="a", ref="fix"), base=dict(sha="b", ref="main"),
                  state="open", changed_files=0, html_url="url", draft=False)
        run = dict(workflow_id=1, id=9, head_sha="a", run_attempt=2, name="CI", event="pull_request",
                   status="completed", conclusion="failure", html_url="url")
        job = dict(name="linux", status="completed", conclusion="failure", html_url="url",
                   started_at="2026-01-01T10:00:00Z", completed_at="2026-01-01T10:01:00Z")
        data = {
            "pulls/1": [pr],
            "commits/a/statuses?per_page=100": [[]],
            "pulls/1/files?per_page=100": [[]],
            "pulls?state=open&per_page=100": [[]],
            "pulls/1/reviews?per_page=100": [[]],
            "actions/runs?head_sha=a&per_page=100": [dict(workflow_runs=[run])],
            "actions/runs/9/attempts/2/jobs?per_page=100": [
                dict(jobs=[dict(job, name="win", completed_at=None)]), dict(jobs=[job])],
        }
        with patch(__name__ + ".api", side_effect=data.__getitem__):
            jobs = report(1)["actions"][0]["jobs"]
            self.assertEqual([j["seconds"] for j in jobs], [60, None])
            self.assertEqual(jobs[0]["result"], "failure")

    def test_snapshot(self):
        from unittest.mock import patch

        pr = dict(number=1, head=dict(sha="a", ref="fix"), base=dict(sha="b", ref="main"),
                  state="open", changed_files=1, html_url="url", draft=True)
        data = {
            "pulls/1": [pr],
            "commits/a/statuses?per_page=100": [[]],
            "pulls/1/files?per_page=100": [[dict(filename="new", previous_filename="old")]],
            "pulls?state=open&per_page=100": [[pr], [dict(pr, number=2)]],
            "pulls/2/files?per_page=100": [[dict(filename="old")]],
            "pulls/1/reviews?per_page=100": [[dict(user=None, state="APPROVED",
                                                  commit_id="old", html_url="url")]],
            "actions/runs?head_sha=a&per_page=100": [dict(workflow_runs=[dict(head_sha="z")])],
        }
        with patch(__name__ + ".api", side_effect=data.__getitem__):
            result = report(1)
            self.assertEqual(result["overlaps"], {2: ["old"]})
            self.assertFalse(result["reviews"][0]["current"])
            self.assertEqual(result["actions"], [])
            data["pulls/1"] = [dict(pr, changed_files=2)]
            with self.assertRaisesRegex(ValueError, "incompleta"):
                report(1)
        reads = iter([[pr], [dict(pr, head=dict(sha="changed"))]])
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
    args = parser.parse_args()
    if args.self_test:
        unittest.main(argv=[sys.argv[0]])
    if not args.pr or args.pr < 1:
        parser.error("Indica o número da PR.")
    try:
        result = report(args.pr, ci_only=args.ci_only)
        if args.baseline:
            previous = json.loads(args.baseline.read_text(encoding="utf-8-sig"))
            result["changes"] = compare(previous, result)
            result["previous_head"] = previous["head"]
        print(json.dumps(result, indent=2))
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, IndexError) as exc:
        sys.exit(f"Relatório indisponível. Verifica gh, permissões e dados. {exc}")

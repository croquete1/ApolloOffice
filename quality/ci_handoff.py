"""Retomar uma PR sem alterar o GitHub. Python 3.10+ e gh autenticado.

python3 quality/ci_handoff.py PR > resumo.json
python3 quality/ci_handoff.py --self-test

Conferir a matriz Windows/Linux e a prova de aceitação por SHA.
O relatório é informativo. Não substitui revisão, aprovação ou CI obrigatório.
Os tempos são por tarefa da última tentativa, não o tempo total do pipeline.
"""

import argparse
import json
import subprocess
import sys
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
    return dict(name=job["name"], status=job["status"], result=job["conclusion"],
                seconds=seconds, url=job["html_url"])


def snapshot(pr):
    return pr["head"]["sha"], pr["base"]["sha"], pr["state"]


def report(number):
    path = f"pulls/{number}"
    pr = api(path)[0]
    sha, base, state = snapshot(pr)
    if state != "open":
        raise ValueError("A PR já não está aberta.")
    files = list(rows(path + "/files"))
    if len(files) != pr["changed_files"]:
        raise ValueError("Lista de ficheiros incompleta.")
    names = {f[k] for f in files for k in ("filename", "previous_filename") if k in f}
    overlaps = {}
    for other in rows("pulls?state=open"):
        n = other["number"]
        if n == number or other["base"]["ref"] != pr["base"]["ref"]:
            continue
        common = set()
        for f in rows(f"pulls/{n}/files"):
            common.update(names.intersection((f["filename"], f.get("previous_filename"))))
        if common:
            overlaps[n] = sorted(common)

    reviews = [dict(login=(r["user"] or {}).get("login"), state=r["state"],
                    current=r["commit_id"] == sha, url=r["html_url"])
               for r in rows(path + "/reviews")]
    runs = []
    for run in rows(f"actions/runs?head_sha={sha}", "workflow_runs"):
        if run["head_sha"] != sha:
            continue
        jobs = [job_info(j) for j in rows(
            f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs", "jobs")]
        jobs.sort(key=lambda j: (j["seconds"] is None, -(j["seconds"] or 0)))
        runs.append(dict(name=run["name"], event=run["event"], url=run["html_url"],
                         attempt=run["run_attempt"], status=run["status"],
                         result=run["conclusion"], jobs=jobs))
    if snapshot(api(path)[0]) != snapshot(pr):
        raise ValueError("A base, o HEAD ou o estado mudou. Repete a consulta.")
    return dict(repo=REPO, pr=number, url=pr["html_url"], branch=pr["head"]["ref"],
                head=sha, base=base, draft=pr["draft"], overlaps=overlaps,
                reviews=reviews, actions=runs, guidance="Conferir a matriz Windows/Linux e a prova de aceitação por SHA.")


class Tests(unittest.TestCase):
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
        run = dict(id=9, head_sha="a", run_attempt=2, name="CI", event="pull_request",
                   status="completed", conclusion="failure", html_url="url")
        job = dict(name="linux", status="completed", conclusion="failure", html_url="url",
                   started_at="2026-01-01T10:00:00Z", completed_at="2026-01-01T10:01:00Z")
        data = {
            "pulls/1": [pr],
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
    args = parser.parse_args()
    if args.self_test:
        unittest.main(argv=[sys.argv[0]])
    if not args.pr or args.pr < 1:
        parser.error("Indica o número da PR.")
    try:
        print(json.dumps(report(args.pr), indent=2))
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError) as exc:
        sys.exit(f"Relatório indisponível. Verifica gh, permissões e dados. {exc}")

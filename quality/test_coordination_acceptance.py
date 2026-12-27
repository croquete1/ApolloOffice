"""Only fixed-target reads may authorize the owner's separate coordination drill."""
import contextlib
from email.message import Message
import io
import json
import unittest
from unittest.mock import patch

import coordination_acceptance as control


def source():
    account = {"id": control.OWNER, "login": "croquete1", "type": "User",
               "url": "https://api.github.com/users/croquete1"}
    permissions = {"admin": True, "push": True}
    commit = {"sha": control.BASE, "url": control.API + "/git/commits/" + control.BASE}
    return {
        "user": dict(account),
        "": {"owner": dict(account), "id": control.REPOSITORY_ID, "url": control.API,
             "full_name": control.REPOSITORY, "private": True, "visibility": "private",
             "default_branch": "main", "fork": False, "archived": False, "disabled": False,
             "permissions": dict(permissions)},
        "/git/ref/heads/main": {"ref": "refs/heads/main", "url": control.API + "/git/refs/heads/main",
                                "object": {**commit, "type": "commit"}},
        "/actions/permissions": {"enabled": False},
        "/git/commits/" + control.BASE: {**commit, "parents": [],
                                         "tree": {"sha": control.TREE, "url": control.API + "/git/trees/" + control.TREE}},
        "/collaborators?affiliation=all&per_page=100": [{**account, "permissions": permissions}],
        "/invitations?per_page=100": [],
        "/keys?per_page=100": [],
        "/hooks?per_page=100": [],
    }


class Policy(unittest.TestCase):
    def setUp(self):
        self.rows = source()
        self.requests = []
        self.failure = None
        self.change = None
        remote = patch.object(control, "request", side_effect=self.read)
        remote.start()
        self.addCleanup(remote.stop)

    def read(self, method, path, body=None):
        self.requests.append((method, path))
        self.assertEqual(method, "GET")
        self.assertIsNone(body)
        self.assertIn(path, self.rows)
        if path == self.failure:
            return 404, {}
        if self.change and path == "/hooks?per_page=100":
            self.change()
        return 200, self.rows[path]

    def test_explicit_read_only_and_no_uncertain_inventory(self):
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            control.main(["--check-policy"])
        value = json.loads(stdout.getvalue())
        self.assertFalse(value["production_authorized"])
        self.assertEqual(value["scope"], "operator_observation_only")
        self.assertEqual(value["other_collaborators"], 0)
        self.assertIn("installed_apps", value["review_required"])
        self.assertEqual([path for method, path in self.requests], list(self.rows) + list(self.rows)[:5])
        for path in self.rows:
            self.failure = path
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                control.policy()
        self.failure = None
        self.assertEqual(control.policy()["base"], control.BASE)

    def test_missing_or_mixed_modes_cannot_write(self):
        with patch.object(control, "exercise") as writes, contextlib.redirect_stderr(io.StringIO()):
            for args in [[], ["--check-policy", "--exercise-private-refs"], ["--exercise"], ["--check"]]:
                with self.assertRaises(SystemExit):
                    control.main(args)
            writes.assert_not_called()
            self.assertEqual(self.requests, [])
            control.main(["--exercise-private-refs"])
            writes.assert_called_once_with()

    def test_incomplete_or_additional_access_stops_before_new_objects(self):
        collaborators = "/collaborators?affiliation=all&per_page=100"
        account = self.rows[collaborators][0]
        for path, invalid in [
            (collaborators, []), (collaborators, [account, account]), (collaborators, {"users": [account]}),
            (collaborators, [account, {"id": 7}]), (collaborators, [{**account, "id": float(control.OWNER)}]),
            (collaborators, [{**account, "permissions": {"admin": 1, "push": True}}]),
            (collaborators, [{**account, "url": "https://example.invalid"}]),
            ("/invitations?per_page=100", [{"invitation": 1}]), ("/keys?per_page=100", None),
            ("/keys?per_page=100", [{"key": "opaque"}]), ("/hooks?per_page=100", [{"config": "opaque"}]),
            ("/actions/permissions", {"enabled": 0}), ("/actions/permissions", {"enabled": True}),
        ]:
            with self.subTest(path=path), patch.dict(self.rows, {path: invalid}), \
                    contextlib.redirect_stdout(io.StringIO()), patch.object(control, "candidate") as create:
                with self.assertRaises(RuntimeError):
                    control.exercise()
                create.assert_not_called()
        self.assertFalse(control.policy()["actions_enabled"])

    def test_recheck_observes_identity_drift_without_emitting_inventory(self):
        self.change = lambda: self.rows[""]["owner"].update(id=7)
        stdout = io.StringIO()
        with self.assertRaises(SystemExit), contextlib.redirect_stdout(stdout):
            control.main(["--check-policy"])
        self.assertEqual(stdout.getvalue(), "")
        self.assertEqual(self.requests[-1], ("GET", ""))
        self.change = None
        self.rows = source()
        control.policy()


class Response(io.BytesIO):
    def __init__(self, data, headers, url):
        super().__init__(data)
        self.headers = Message()
        self.headers["Content-Type"] = "application/json; charset=utf-8"
        for key, value in headers:
            self.headers[key] = value
        self.url = url
        self.limits = []

    def geturl(self):
        return self.url

    def read(self, limit=-1):
        self.limits.append(limit)
        return super().read(limit)


class CompleteResponse(unittest.TestCase):
    def test_unpaged_bounded_unique_response(self):
        url = control.API + "/hooks?per_page=100"
        size = ("Content-Length", "2")
        for headers in [[], [size, ("Content-Type", "text/plain")],
                        [size, ("Link", '<other>; rel="next"')], [size, ("Link", "")], [size, size],
                        [size, ("Transfer-Encoding", "chunked")], [("Content-Encoding", "gzip")],
                        [("Content-Length", str(control.MAX + 1))]]:
            stream = Response(b"[]", headers, url)
            with self.assertRaises(RuntimeError):
                control.response_data(stream, url)
            self.assertEqual(stream.limits, [])
        chunked = [("Transfer-Encoding", "chunked")]
        for raw, headers in [(b"[]", [("Content-Length", "4")]), (b" " * control.MAX + b"[]", chunked),
                             (b'[{"id":1,"id":2}]', chunked), (b"[NaN]", chunked), (b"[1e999]", chunked)]:
            stream = Response(raw, headers, url)
            with self.assertRaises((ValueError, RuntimeError)):
                control.response_data(stream, url)
            self.assertEqual(stream.limits, [control.MAX + 1])
        with self.assertRaises(RuntimeError):
            control.response_data(Response(b"[]", [size], url + "x"), url)
        for headers in [[size], [("Transfer-Encoding", "chunked")]]:
            self.assertEqual(control.response_data(Response(b"[]", headers, url), url), [])

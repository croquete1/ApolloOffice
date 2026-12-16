"""Controls for exact CI ownership and cleanup readback without a Docker daemon."""
import subprocess
import unittest

from ci_docker_cleanup import LEGACY_IMAGE, cleanup, inventory_commands


NAME = "apollo-ci-123-2"
UNTRUSTED = NAME + "-u-0123456789ab"
FIXTURE = NAME + "-build-failure"
TAG = "apollo-office-ci-failure:" + NAME + "-618-valid"


class FakeDocker:
    def __init__(self):
        self.resources = {
            "containers": {NAME, UNTRUSTED, FIXTURE, NAME + "0", NAME + "-u-not-owned", "production"},
            "volumes": {NAME + "-work", UNTRUSTED + "-npm", FIXTURE + "-cargo", "production-work"},
            "images": {TAG, LEGACY_IMAGE, "apollo-office-build:123456789a", TAG + "-foreign"},
        }
        self.calls = []
        self.keep = set()
        self.fail_inventory = None

    def __call__(self, argv, **kwargs):
        args = tuple(argv[1:])
        self.calls.append(args)
        for kind, command in inventory_commands().items():
            if args == command:
                if kind == self.fail_inventory:
                    raise subprocess.CalledProcessError(1, argv)
                return subprocess.CompletedProcess(argv, 0, "\n".join(sorted(self.resources[kind])), "")
        if args[0] == "unpause":
            return subprocess.CompletedProcess(argv, 1, "", "not paused")
        kind = {"rm": "containers", "volume": "volumes", "image": "images"}[args[0]]
        resource = args[-1]
        if resource not in self.keep:
            self.resources[kind].discard(resource)
        return subprocess.CompletedProcess(argv, int(resource in self.keep), "", "")


class CleanupTests(unittest.TestCase):
    def test_exact_ownership_and_order(self):
        fake = FakeDocker()
        cleanup(NAME, "1", fake)
        self.assertEqual(fake.resources, {
            "containers": {NAME + "0", NAME + "-u-not-owned", "production"},
            "volumes": {"production-work"},
            "images": {"apollo-office-build:123456789a", TAG + "-foreign"},
        })
        removals = [args[0] for args in fake.calls if args[0] == "rm" or args[:2] in (("volume", "rm"), ("image", "rm"))]
        self.assertEqual(removals, ["rm"] * 3 + ["volume"] * 3 + ["image"] * 2)

    def test_invalid_authorization_has_no_effect(self):
        for name, auth in ((NAME, "0"), ("production", "1"), (NAME + "-u-a", "1")):
            fake = FakeDocker()
            with self.assertRaises(ValueError):
                cleanup(name, auth, fake)
            self.assertEqual(fake.calls, [])

    def test_removal_failure_is_not_green(self):
        fake = FakeDocker()
        fake.keep.add(UNTRUSTED)
        with self.assertRaisesRegex(RuntimeError, "containers still present"):
            cleanup(NAME, "1", fake)
        self.assertNotIn(NAME + "-work", fake.resources["volumes"])

    def test_inventory_failure_is_not_absence(self):
        fake = FakeDocker()
        fake.fail_inventory = "volumes"
        with self.assertRaisesRegex(RuntimeError, "volumes final inventory unavailable"):
            cleanup(NAME, "1", fake)
        self.assertIn(NAME + "-work", fake.resources["volumes"])

    def test_unpause_timeout_still_attempts_removal(self):
        class StalledUnpause(FakeDocker):
            def __call__(self, argv, **kwargs):
                if argv[1:] == ["unpause", NAME]:
                    self.calls.append(tuple(argv[1:]))
                    raise subprocess.TimeoutExpired(argv, kwargs["timeout"])
                return super().__call__(argv, **kwargs)

        fake = StalledUnpause()
        cleanup(NAME, "1", fake)
        self.assertIn(("rm", "-f", NAME), fake.calls)
        self.assertNotIn(NAME, fake.resources["containers"])

    def test_mutation_deadline_reserves_final_inventory(self):
        elapsed = [0]

        class SlowDocker(FakeDocker):
            def __call__(self, argv, **kwargs):
                # Simulate each Docker call consuming its entire allowance.
                elapsed[0] += kwargs["timeout"]
                return super().__call__(argv, **kwargs)

        fake = SlowDocker()
        with self.assertRaisesRegex(RuntimeError, "still present"):
            cleanup(NAME, "1", fake, clock=lambda: elapsed[0])
        self.assertLessEqual(elapsed[0], 210)
        self.assertEqual(fake.calls[-3:], list(inventory_commands().values()))

    def test_final_inventory_deadline_cannot_report_success(self):
        elapsed = [0]

        class SlowReadback(FakeDocker):
            def __call__(self, argv, **kwargs):
                args = tuple(argv[1:])
                if args in inventory_commands().values() and args in self.calls:
                    elapsed[0] += kwargs["timeout"]
                    raise subprocess.TimeoutExpired(argv, kwargs["timeout"])
                return super().__call__(argv, **kwargs)

        fake = SlowReadback()
        with self.assertRaisesRegex(RuntimeError, "final inventory unavailable"):
            cleanup(NAME, "1", fake, clock=lambda: elapsed[0])
        self.assertEqual(elapsed[0], 90)

    def test_idempotent_cleanup(self):
        fake = FakeDocker()
        cleanup(NAME, "1", fake)
        fake.calls.clear()
        cleanup(NAME, "1", fake)
        self.assertEqual(len(fake.calls), 6)


if __name__ == "__main__":
    unittest.main()

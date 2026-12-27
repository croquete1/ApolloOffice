"""Verify the image measurement contract without Docker or external downloads."""
import subprocess
import unittest
from unittest.mock import patch

from worker_node_acceptance import worker_image_size


@patch("worker_docker.executable", new=lambda: "docker")
@patch.dict("os.environ", {}, clear=True)
class WorkerImageSizeTests(unittest.TestCase):
    @patch("worker_node_acceptance.subprocess.run")
    def test_reads_size_from_immutable_container_image_id(self, run):
        image = "sha256:" + "a" * 64
        run.side_effect = [
            subprocess.CompletedProcess([], 0, stdout=image + "\n"),
            subprocess.CompletedProcess([], 0, stdout="123456789\n"),
        ]
        self.assertEqual(worker_image_size("apollo-ci-1-1"), 123456789)
        for call in run.call_args_list:
            argv = call.args[0]
            self.assertTrue(argv[1].startswith("--host=") and argv[2].startswith("--config="))
        def invocation(index):
            args = run.call_args_list[index].args[0]
            return [args[0], *args[3:]]

        self.assertEqual(invocation(0),
                         ["docker", "inspect", "-f", "{{.Image}}", "apollo-ci-1-1"])
        self.assertEqual(invocation(1),
                         ["docker", "image", "inspect", "-f", "{{.Size}}", image])
        self.assertTrue(all(call.kwargs["check"] for call in run.call_args_list))

    @patch("worker_node_acceptance.subprocess.run")
    def test_rejects_missing_ambiguous_or_invalid_identity_and_size(self, run):
        image = "sha256:" + "b" * 64
        for bad in ("", "worker:latest", image + "\n" + image, "sha256:abc"):
            with self.subTest(identity=bad):
                run.reset_mock()
                run.side_effect = [subprocess.CompletedProcess([], 0, stdout=bad)]
                with self.assertRaises(RuntimeError):
                    worker_image_size("apollo-ci-1-1")
                self.assertEqual(run.call_count, 1)
        for bad in ("", "0", "-1", "1.5", "12\n34", "9" * 17):
            with self.subTest(size=bad):
                run.reset_mock()
                run.side_effect = [
                    subprocess.CompletedProcess([], 0, stdout=image),
                    subprocess.CompletedProcess([], 0, stdout=bad),
                ]
                with self.assertRaises(RuntimeError):
                    worker_image_size("apollo-ci-1-1")
                self.assertEqual(run.call_count, 2)


if __name__ == "__main__":
    unittest.main()

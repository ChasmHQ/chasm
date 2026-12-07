"""Synthetic checks for the disabled live entry points; no services are started."""
import unittest
from unittest import mock

import profile_lifecycle
import run


class RunnerSafetyTests(unittest.TestCase):
    def test_main_fails_before_spawning_or_creating_workspace(self):
        with mock.patch.object(run.subprocess, "Popen", side_effect=AssertionError("spawned")), \
             mock.patch.object(run.tempfile, "mkdtemp", side_effect=AssertionError("created workspace")):
            with self.assertRaisesRegex(SystemExit, "owned control and node endpoints"):
                run.main()

    def test_cleanup_only_uses_given_process_handle_and_is_bounded(self):
        owned = mock.Mock()
        unrelated = mock.Mock()
        owned.poll.return_value = None
        owned.wait.side_effect = [run.subprocess.TimeoutExpired("owned", 15), 0]
        run.stop_owned_process(owned)
        owned.terminate.assert_called_once_with()
        owned.kill.assert_called_once_with()
        self.assertEqual(owned.wait.call_args_list, [mock.call(timeout=15), mock.call(timeout=15)])
        unrelated.assert_not_called()
        unrelated.terminate.assert_not_called()
        unrelated.kill.assert_not_called()

    def test_cleanup_reports_a_process_that_does_not_exit(self):
        owned = mock.Mock()
        owned.poll.return_value = None
        owned.wait.side_effect = run.subprocess.TimeoutExpired("owned", 15)
        with self.assertRaises(run.subprocess.TimeoutExpired):
            run.stop_owned_process(owned)
        self.assertEqual(owned.wait.call_count, 2)

    def test_lifecycle_fails_before_using_workspace_or_starting_node(self):
        with mock.patch.object(profile_lifecycle.subprocess, "Popen", side_effect=AssertionError("spawned")), \
             mock.patch.object(profile_lifecycle.chasm, "rpc", side_effect=AssertionError("RPC")):
            with self.assertRaisesRegex(SystemExit, "owned control and node endpoints"):
                profile_lifecycle.run(None)


if __name__ == "__main__":
    unittest.main()

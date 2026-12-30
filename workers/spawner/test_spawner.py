from __future__ import annotations

import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(__file__))
import spawner  # noqa: E402


OMP_TYPE = {
    "id": "omp",
    "bin": "omp",
    "subcommand": [],
    "model_flag": "--model",
    "effort_flag": "--thinking",
    "prompt_flag": None,
    "print_prompt_flag": "-p",
    "ask_args": ["--approval-mode", "always-ask"],
    "auto_edit_args": ["--approval-mode", "write"],
    "yolo_args": ["--approval-mode", "yolo"],
    "sandbox_off_args": [],
    "mcp_approve_args": [],
    "extra_args": [],
}


class SpawnerTests(unittest.TestCase):
    def test_build_command_uses_server_agent_type_flags(self) -> None:
        profile = {
            "id": "PRF-1",
            "label": "OMP Fireworks DeepSeek",
            "agent": "omp",
            "model": "fireworks/deepseek-v4.1-flash",
            "effort": "high",
            "permission_mode": "auto_edit",
            "sandbox": "default",
        }
        argv = spawner.build_command(OMP_TYPE, profile, "Fix the bug")
        self.assertEqual(
            argv,
            [
                "omp",
                "--approval-mode",
                "write",
                "--model",
                "fireworks/deepseek-v4.1-flash",
                "--thinking",
                "high",
                "-p",
                "Fix the bug",
            ],
        )

    def test_resolve_profile_fails_loudly_pointing_to_settings(self) -> None:
        with self.assertRaises(spawner.ConfigError) as ctx:
            spawner.resolve_profile("missing-bot", [])
        self.assertIn("Settings", str(ctx.exception))

    def test_resolve_agent_type_fails_loudly_pointing_to_settings(self) -> None:
        profile = {"id": "PRF-1", "label": "Mystery", "agent": "unknown-cli"}
        with self.assertRaises(spawner.ConfigError) as ctx:
            spawner.resolve_agent_type(profile, [OMP_TYPE])
        self.assertIn("Settings", str(ctx.exception))

    def test_normalize_repo_slug_and_mapped_override(self) -> None:
        self.assertEqual(
            spawner.normalize_repo_slug("https://github.com/phin-tech/infinite-monkeys.git"),
            "phin-tech/infinite-monkeys",
        )
        mapping = spawner.parse_repo_mappings(["phin-tech/infinite-monkeys=/tmp/im"])
        self.assertEqual(
            spawner.ensure_workspace(
                repo="phin-tech/infinite-monkeys",
                default_branch="main",
                run_id="RUN-1",
                issue_id="WORK-1",
                repo_map=mapping,
                workspace_dir="/tmp/unused",
                default_cwd="/fallback",
            ),
            os.path.abspath("/tmp/im"),
        )
        self.assertEqual(
            spawner.ensure_workspace(
                repo=None,
                default_branch="main",
                run_id="RUN-2",
                issue_id=None,
                repo_map=mapping,
                workspace_dir="/tmp/unused",
                default_cwd="/fallback",
            ),
            "/fallback",
        )

    def test_pick_claimable_run_skips_unconfigured_agents_and_picks_oldest(self) -> None:
        profiles = [{"id": "PRF-705e0693", "label": "OMP Fireworks DeepSeek", "agent": "omp"}]
        queued = [
            {"id": "RUN-new", "agent_name": "PRF-705e0693"},
            {"id": "RUN-old", "agent_name": "OMP Fireworks DeepSeek"},
            {"id": "RUN-unknown", "agent_name": "triage-bot"},
        ]
        warned: set[str] = set()
        picked = spawner.pick_claimable_run(queued, profiles, warned)
        self.assertIsNotNone(picked)
        assert picked is not None
        self.assertEqual(picked["id"], "RUN-old")
        self.assertIn("RUN-unknown", warned)

    def test_with_checkin_instructions_appends_comment_url(self) -> None:
        out = spawner.with_checkin_instructions(
            "Do the work", "http://127.0.0.1:8088", "WORK-123", "RUN-456"
        )
        self.assertIn("/issues/WORK-123/comments", out)
        self.assertIn("RUN-456", out)
        self.assertEqual(
            spawner.with_checkin_instructions("Solo", "http://127.0.0.1:8088", None, "RUN-1"),
            "Solo",
        )

    def test_tail_file_truncates_from_end(self) -> None:
        with tempfile.NamedTemporaryFile("w", delete=False) as tmp:
            tmp.write("a" * 50 + "END")
            path = tmp.name
        try:
            self.assertEqual(spawner.tail_file(path, max_chars=10), "aaaaaaaEND")
        finally:
            os.unlink(path)


if __name__ == "__main__":
    unittest.main()

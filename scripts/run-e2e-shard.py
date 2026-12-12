#!/usr/bin/env python3
"""Run a deterministic, complete partition slice across modular server E2E targets."""
import argparse
from collections import defaultdict
import subprocess
import sys

DEFAULT_TARGETS = (
    "e2e_core",
    "e2e_claude",
    "e2e_codex",
    "e2e_traex",
    "e2e_opencode",
    "e2e_agy",
    "e2e_cursor",
    "e2e_queue",
    "e2e_workspace",
    "e2e_skills_env",
    "e2e_lifecycle",
    "e2e_peer",
)


def discover_tests(package: str, targets: list[str]) -> list[tuple[str, str]]:
    discovered: list[tuple[str, str]] = []
    for target in targets:
        result = subprocess.run(
            [
                "cargo",
                "test",
                "-p",
                package,
                "--test",
                target,
                "--locked",
                "--",
                "--list",
                "--format=terse",
            ],
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        )
        names = sorted(
            {
                line[: -len(": test")].strip()
                for line in result.stdout.splitlines()
                if line.endswith(": test") and line[: -len(": test")].strip()
            }
        )
        if not names:
            raise RuntimeError(f"no tests discovered for {package} --test {target}")
        discovered.extend((target, name) for name in names)
    return sorted(discovered)


def partition(
    tests: list[tuple[str, str]], shard: int, shards: int
) -> list[tuple[str, str]]:
    if shards < 1 or shard < 1 or shard > shards:
        raise ValueError(f"invalid shard {shard}/{shards}")
    buckets = [tests[offset::shards] for offset in range(shards)]
    covered = [item for bucket in buckets for item in bucket]
    if len(covered) != len(tests) or set(covered) != set(tests):
        raise RuntimeError("shard partition is not a complete bijection")
    selected = buckets[shard - 1]
    if not selected:
        raise RuntimeError(f"shard {shard}/{shards} is empty for {len(tests)} tests")
    return selected


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--shard", type=int, default=1, help="1-based shard index")
    parser.add_argument("--shards", type=int, default=1, help="Total shard count")
    parser.add_argument("--package", default="continue-server")
    parser.add_argument(
        "--test",
        action="append",
        dest="targets",
        help="Specific --test target(s) to partition (defaults to all modular server E2E targets)",
    )
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="Compile, list, and verify shard completeness without running tests",
    )
    parser.add_argument(
        "--needs-legacy-server",
        action="store_true",
        help="Print 'true' if the selected slice contains the legacy v1 server regression, else 'false'",
    )
    args = parser.parse_args()

    targets = args.targets or list(DEFAULT_TARGETS)
    tests = discover_tests(args.package, targets)
    selected = partition(tests, args.shard, args.shards)
    if args.needs_legacy_server:
        needs = any(
            name == "busy_server_with_one_pending_close_releases_other_owned_processes"
            for _, name in selected
        )
        print("true" if needs else "false")
        return 0

    grouped: dict[str, list[str]] = defaultdict(list)
    for target, name in selected:
        grouped[target].append(name)

    print(
        f"E2E shard {args.shard}/{args.shards}: selected {len(selected)} of {len(tests)} tests across {len(grouped)} target(s)",
        flush=True,
    )
    if args.verify_only:
        return 0

    for target in targets:
        names = grouped.get(target)
        if not names:
            continue
        print(f"  -> {target} ({len(names)} tests)", flush=True)
        completed = subprocess.run(
            [
                "cargo",
                "test",
                "-p",
                args.package,
                "--test",
                target,
                "--locked",
                "--",
                "--exact",
                *names,
                "--test-threads=1",
            ],
            check=False,
        )
        if completed.returncode != 0:
            return completed.returncode
    return 0


if __name__ == "__main__":
    sys.exit(main())

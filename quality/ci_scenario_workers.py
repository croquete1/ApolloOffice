"""Validate the scenario concurrency budget for process acceptance fixtures."""
import os


def scenario_workers(environ=None):
    value = (os.environ if environ is None else environ).get(
        "APOLLO_CI_SCENARIO_WORKERS", "2")
    if value not in ("1", "2"):
        raise ValueError("APOLLO_CI_SCENARIO_WORKERS must be 1 or 2")
    return int(value)

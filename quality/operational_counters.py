"""Compare validated process-local counters without inventing exact deltas."""

MAX_U64 = 2**64 - 1
GH_COUNTERS = ("attempts", "api_attempts", "paginated_api_attempts", "completed", "spawned", "failed")


def coherent_counters(counters, *, interval=False):
    # A completion without an OS spawn is a spawn failure, never a success.
    # An interval can finish operations that started before its first sample.
    return (counters["paginated_api_attempts"] <= counters["api_attempts"] <= counters["attempts"]
            and counters["spawned"] <= counters["completed"]
            and counters["completed"] - counters["spawned"] <= counters["failed"] <= counters["completed"]
            and (interval or counters["completed"] <= counters["attempts"]))


def comparable_delta(previous, current, keys):
    if previous["generation"] != current["generation"]:
        return None
    if any(previous[key] == MAX_U64 or current[key] == MAX_U64 for key in keys):
        return None  # Saturated counters cannot establish an exact delta.
    delta = {key: current[key] - previous[key] for key in keys}
    if any(value < 0 for value in delta.values()):
        return None
    # Completion can belong to an attempt started before this interval.
    if not coherent_counters(delta, interval=True):
        return None
    return delta

"""Compare validated process-local counters without inventing exact deltas."""

MAX_U64 = 2**64 - 1
GH_COUNTERS = ("attempts", "api_attempts", "paginated_api_attempts", "completed", "spawned", "failed")


def comparable_delta(previous, current, keys):
    if previous["generation"] != current["generation"]:
        return None
    if any(previous[key] == MAX_U64 or current[key] == MAX_U64 for key in keys):
        return None  # Saturated counters cannot establish an exact delta.
    delta = {key: current[key] - previous[key] for key in keys}
    if any(value < 0 for value in delta.values()):
        return None
    # Completion can belong to an attempt started before this interval.
    if not (delta["paginated_api_attempts"] <= delta["api_attempts"] <= delta["attempts"]
            and delta["spawned"] <= delta["completed"]
            and delta["failed"] <= delta["completed"]):
        return None
    return delta

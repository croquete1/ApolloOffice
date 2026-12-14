"""Count parsed CLI page documents, not HTTP requests or complete inventories."""

from operational_counters import GH_COUNTERS, MAX_U64, comparable_delta

KEYS = ("parsed_streams", "parsed_page_documents", "rejected_streams")


def project_pagination(value, cli):
    if not isinstance(value, dict) or cli is None:
        return None
    result = {key: value.get(key) for key in KEYS}
    if any(type(n) is not int or not 0 <= n <= MAX_U64 for n in result.values()):
        return None
    streams, pages, rejected = (result[key] for key in KEYS)
    if (streams > pages or (streams == 0) != (pages == 0)
            or streams + rejected > min(cli["paginated_api_attempts"], cli["spawned"],
                                       cli["completed"] - cli["failed"])):
        return None
    return result


def page_delta(previous, current):
    before_gen, before = previous
    after_gen, after = current
    if before_gen != after_gen:
        return None
    if any(MAX_U64 in (before[key], after[key]) for key in KEYS):
        return None
    delta = {key: after[key] - before[key] for key in KEYS}
    streams, pages, _ = (delta[key] for key in KEYS)
    if (any(n < 0 for n in delta.values()) or pages < streams
            or (pages == 0) != (streams == 0)):
        return None
    return delta


class PaginationObservations:
    def __init__(self):
        self.previous = None
        self.previous_cli = None
        self.samples = self.intervals = self.discontinuities = 0
        self.total = dict.fromkeys(KEYS, 0)

    def observe(self, value, cli):
        projected = project_pagination(value, cli)
        if projected is None:
            self.previous = None
            self.previous_cli = None
            return
        self.samples += 1
        current = (cli["generation"], projected)
        if self.previous is not None:
            authority = comparable_delta(self.previous_cli, cli, GH_COUNTERS)
            delta = page_delta(self.previous, current) if authority is not None else None
            if delta is None:
                self.discontinuities += 1
            else:
                self.intervals += 1
                for key in KEYS:
                    self.total[key] += delta[key]
        self.previous = current
        self.previous_cli = dict(cli)

    def report(self, successful):
        return {"valid_samples": self.samples,
                "unknown_successful_samples": successful - self.samples,
                "comparable_intervals": self.intervals,
                "discontinuities": self.discontinuities,
                "observed_delta": self.total if self.intervals else None,
                "counts_http_requests": False}

"""Describe source-clock observations without claiming authenticity or uptime."""

MAX_EPOCH_MS = 253_402_300_799_999


def epoch(value):
    return type(value) is int and 0 < value <= MAX_EPOCH_MS


class SourceClock:
    def __init__(self, interval):
        self.threshold = 2 * interval * 1000
        self.previous = None
        self.source_known = self.age_known = self.future = self.old = 0
        self.comparable = self.repeated = self.regressed = 0
        self.minimum = self.maximum = None

    def observe(self, item):
        if item.get("status") != "ok" or not epoch(item.get("source_time_ms")):
            self.previous = None
            return
        source = item["source_time_ms"]
        self.source_known += 1
        if self.previous is not None:
            self.comparable += 1
            self.repeated += source == self.previous
            self.regressed += source < self.previous
        self.previous = source
        observed = item.get("observed_epoch_ms")
        if not epoch(observed):
            return
        age = observed - source
        if age < 0:
            self.future += 1
            return
        self.age_known += 1
        self.old += age > self.threshold
        self.minimum = age if self.minimum is None else min(self.minimum, age)
        self.maximum = age if self.maximum is None else max(self.maximum, age)

    def report(self, successful):
        return {"source_timestamp_samples": self.source_known,
                "unknown_source_timestamp_samples": successful - self.source_known,
                "adjacent_comparable_pairs": self.comparable,
                "repeated_source_timestamp_pairs": self.repeated,
                "regressed_source_timestamp_pairs": self.regressed,
                "future_source_timestamp_samples": self.future,
                "age_samples": self.age_known,
                "min_age_ms": self.minimum, "max_age_ms": self.maximum,
                "age_threshold_ms": self.threshold,
                "age_over_threshold_samples": self.old}

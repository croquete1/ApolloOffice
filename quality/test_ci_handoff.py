"""Include the standalone CI handoff checks in the regular quality suite."""

if __package__:
    from . import ci_handoff
else:
    import ci_handoff


def load_tests(loader, tests, pattern):
    return loader.loadTestsFromModule(ci_handoff)

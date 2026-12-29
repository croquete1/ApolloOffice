// node --test quality/control-room.pipeline.test.mjs
// Runs the exact pipeline/counting implementation against a DOM-free fixture.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../ui/control-room.js", import.meta.url), "utf8");
const from = source.indexOf("  // Unlike the limited queue preview");
const to = source.indexOf("  const renderMerges = (s) =>", from);
assert.ok(from >= 0 && to > from, "pipeline implementation must be present");
const implementation = source.slice(from, to);

function fixture() {
  const stages = [];
  const phases = Array.from({length: 4}, () => ({
    dataset: {},
    value: {textContent: ""},
    querySelector(selector) {
      assert.equal(selector, ".ao-check-count");
      return this.value;
    },
    setAttribute(name, value) {
      assert.equal(name, "aria-label");
      this.label = value;
    }
  }));
  let updates = 0;
  const pipeline = {
    children: stages,
    set innerHTML(markup) {
      assert.match(markup, /ao-pipeline-stage/);
      stages.length = 0;
      for (let i = 0; i < 10; i++) {
        let active = false;
        const value = { textContent: "" };
        const attributes = {};
        stages.push({
          classList: { toggle(name, flag) {
            assert.equal(name, "is-busy");
            active = flag;
            updates++;
          } },
          querySelector(selector) {
            assert.equal(selector, ".ao-pipeline-value");
            return value;
          },
          setAttribute(name, text) {
            attributes[name] = text;
          },
          get active() { return active; },
          get count() { return value.textContent; },
          get label() { return attributes["aria-label"]; }
        });
      }
    }
  };
  const script = `(() => {
    let lastPipelineSignature = "", selectedRepo = "";
    const safeArray = (value) => Array.isArray(value) ? value : [];
    const byId = (id) => {
      if (id === "aoOfficeCheck") return {children: __phases};
      if (id !== "aoPipeline") throw Error("unexpected DOM lookup");
      return __scene;
    };
    const formatNum = (number) => Number(number || 0).toLocaleString("pt-PT");
    ${implementation}
    return { renderPipeline, renderOfficeCheck, countTotals, countsForRepo, pipelineSteps,
             select(repo) { selectedRepo = repo; } };
  })()`;
  const api = runInNewContext(script, {__scene: pipeline, __phases: phases});
  return { api, stages, phases, get updates() { return updates; } };
}

test("project totals stay scoped beyond the preview and restore the global snapshot", () => {
  const {api, stages, phases} = fixture();
  const state = {
    n: {ready: 2, fix: 1, review: 4, done: 6, drop: 3},
    q: [{id: 1, repo: "org/a", st: "fix"}],
    byRepo: [
      {repo: "org/a", st: "done", n: 6}, {repo: "org/a", st: "fix", n: 1},
      {repo: "org/a", st: "review", n: 2}, {repo: "org/b", st: "drop", n: 3},
      {repo: "org/b", st: "ready", n: 2}, {repo: "org/b", st: "review", n: 2}
    ]
  };
  function check(project, active, done, ready, fix, review) {
    api.select(project);
    const counts = api.countsForRepo(state);
    api.renderPipeline(state, counts);
    api.renderOfficeCheck(state, counts);
    assert.deepEqual({...api.countTotals(state, counts)}, {active, done});
    assert.deepEqual({...api.countTotals(state)}, {active, done});
    assert.deepEqual(stages.map(s => Number(s.count)), [ready,0,0,0,fix,0,review,0,0,0]);
    assert.deepEqual(phases.map(p => Number(p.value.textContent)), [ready + fix,0,review,0]);
    assert.equal(phases[2].dataset.active, String(review > 0));
  }
  check("", 7, 6, 2, 1, 4);
  check("org/a", 3, 6, 0, 1, 2);
  check("org/b", 4, 0, 2, 0, 2);
  check("org/unknown", 0, 0, 0, 0, 0);
  check("", 7, 6, 2, 1, 4);
  state.n.review = 9;
  state.byRepo[2].n = 7;
  check("org/a", 8, 6, 0, 1, 7);
  check("", 12, 6, 2, 1, 9);
});

test("pipeline uses real phase totals independently of the limited queue", () => {
  const x = fixture();
  x.api.renderPipeline({
    n: {vet:4,ready:1,hunt:2,repro:0,fix:3,ci:1,review:2,gate:1,approve:5,submit:1,done:26,drop:7},
    q: [{id: 1, st:"ci"}]
  });
  assert.deepEqual(x.stages.map((s) => s.count), ["1","4","2","0","3","1","2","1","5","1"]);
  assert.deepEqual(x.stages.map((s) => s.active), [true,true,true,false,true,true,true,true,true,true]);
  assert.match(x.stages[8].label, /Aprovação: 5 tarefas/);
  assert.match(x.stages[7].label, /Validação: 1 tarefa/);
  assert.match(x.stages[9].label, /Submissão: 1 tarefa/);
});

test("active and finished metrics derive from the full status map", () => {
  const x = fixture();
  const totals = x.api.countTotals({
    n: {ready: 7, fix: 13, approve: 9, done: 88, drop: 11},
    q: []
  });
  assert.equal(totals.active, 29);
  assert.equal(totals.done, 88);
});

test("unchanged snapshots do not trigger DOM writes", () => {
  const x = fixture(), state = {n: {fix: 2, review: 4}};
  x.api.renderPipeline(state);
  const changes = x.updates;
  x.api.renderPipeline(state);
  assert.equal(x.updates, changes);
  x.api.renderPipeline({n: {fix: 3, review: 4}});
  assert.equal(x.updates, changes + 10);
});

test("absent or invalid numeric counts remain harmless", () => {
  const x = fixture();
  x.api.renderPipeline({n: {fix: -3,ci: "not-a-number",review: null}});
  assert.deepEqual(x.stages.map((s) => s.count), ["0","0","0","0","0","0","0","0","0","0"]);
  assert.equal(x.api.countTotals({n: {ready:-4,done: null}}).active, 0);
});

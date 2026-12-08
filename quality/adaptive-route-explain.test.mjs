import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";
const source=readFileSync(new URL("../ui/p.js",import.meta.url),"utf8").replace(/\r\n/g,"\n");
const start=source.indexOf("    const routeRows = ");
const end=source.indexOf("\n",source.indexOf("    const adaptiveRoute = ",start));
assert.ok(start>=0 && end>start);
const esc=s=>String(s??"").replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"})[c]);
const render=j=>runInNewContext(source.slice(start,end)+"\nadaptiveRoute;",{j,esc,Number,Math,Array});
test("adaptive route shows exclusions, history scope, sample age and cost policy",()=>{
  const html=render({adaptive_route:{model:"codex:",reason:"historical_first_pass",preferred:"cc:sonnet",reviewer:"cc:opus",
    samples:[{model:"codex:",accepted:4,attempts:5,age_ms:7200000}],history_evaluated:true,history_scope:"repair",
    history_metric:"first_author_pass",excluded:[{model:"cc:opus",role:"big",reason:"reviewer_not_independent"}],
    cost_policy:"explicit_subscription_routes_only"}});
  assert.match(html,/4\/5 primeiras tentativas aprovadas · última há 2 h/);
  assert.match(html,/Histórico: repair · métrica first_author_pass/);
  assert.match(html,/Excluído: cc:opus \(big\) · reviewer_not_independent/);
  assert.match(html,/Custo: explicit_subscription_routes_only/);
});
test("route without history says so and escapes untrusted values",()=>{
  const html=render({adaptive_route:{model:"<b>x</b>",reason:"configured_baseline",history_evaluated:false,excluded:[{model:"<i>",role:"fixer",reason:"provider_unavailable"}]}});
  assert.match(html,/Histórico não usado nesta decisão/);
  assert.doesNotMatch(html,/<b>x<\/b>|<i>/);
});
test("no adaptive route renders nothing",()=>{
  assert.equal(render({}),"");
});
test("malformed samples or exclusions and negative ages never throw or mislead",()=>{
  for(const bad of [{}, [null], [1], "x", [[]]]){
    const html=render({adaptive_route:{model:"codex:",reason:"r",samples:bad,excluded:bad}});
    assert.match(html,/codex:/);
    assert.doesNotMatch(html,/Excluído|primeiras tentativas/);
  }
  const html=render({adaptive_route:{model:"codex:",samples:[{model:"codex:",accepted:1,attempts:1,age_ms:-3600000}]}});
  assert.doesNotMatch(html,/última há/);
});

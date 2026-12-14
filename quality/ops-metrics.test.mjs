import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";
const source=readFileSync(new URL("../ui/p.js",import.meta.url),"utf8").replace(/\r\n/g,"\n");
const start=source.indexOf("  const opsMetricsHtml = ");
const end=source.indexOf("  const costs = async",start);
assert.ok(start>=0 && end>start);
const esc=s=>String(s??"").replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"})[c]);
const render=m=>runInNewContext(source.slice(start,end)+"\nopsMetricsHtml(m);",{m,esc,Number,Math,Array});
const row={repo:"o/r",model:"m1",jobs:4,first_pass:{samples:4,accepted:2,rate:0.5},
  prs:{merged:3,closed:1,open:0,unknown_state:2,decided:4,merge_rate:0.75,merged_default:1,merged_other:1,merged_target_unknown:1},validated_per_30d:1,
  cost:{validated_with_complete_cost:1,validated_with_unknown_cost:2,paid_usd_per_validated_fix:2,subscription_value_usd_per_validated_fix:1}};
test("both windows show counts beside rates, costs and phases",()=>{
  const html=render({baseline:{days:60,by_repo_model:[],phases:[]},
    current:{days:30,by_repo_model:[row],phases:[{repo:"o/r",phase:"ci",samples:1,median_ms:3000,avg_ms:3000}],
      phase_history:{"o/r":{complete:4,partial:1,none:1}},jobs_in_open_phase:{"o/r":3}},
    comparison:{min_samples:5,first_pass_rate:null,merge_rate:0.25}});
  assert.match(html,/Baseline: sem jobs/);
  assert.match(html,/2\/4 · 50%/);
  assert.match(html,/3\/4 \(0 abertos\)/);
  assert.match(html,/\$2\.00/);
  assert.match(html,/<td class="n">2<\/td><\/tr>/,"unknown-cost validated fixes are shown");
  assert.match(html,/<td>ci<\/td><td class="n">1<\/td><td class="n">3 s<\/td>/);
  assert.match(html,/1\.ª passagem amostras insuficientes, merge \+25 p\.p\./);
  assert.match(html,/não efeito causal/);
  assert.match(html,/3\/4 \(0 abertos\)<\/td><td class="n">2<\/td>/,"PRs with unknown state are shown apart");
  assert.match(html,/<td>o\/r<\/td><td class="n">4<\/td><td class="n">1<\/td><td class="n">1<\/td><td class="n">3<\/td>/,"complete, partial, none and open-phase counts");
  assert.match(html,/modelo da primeira tentativa/);
});
test("PR cost attribution is separate from known receipt consumption",()=>{
  const html=render({baseline:{days:60,by_repo_model:[row],phases:[]},
    current:{days:30,by_repo_model:[row],phases:[],consumption_by_repo_model:[
      {repo:"o/r",model:"mA",receipts:2,unknown_receipts:1,known_paid_usd:0.8,known_subscription_value_usd:null},
      {repo:"o/r",model:"mB",receipts:1,unknown_receipts:0,known_paid_usd:0.2,known_subscription_value_usd:null}]},
    comparison:{}});
  assert.match(html,/PRs únicas com merge\/decididas/);
  assert.match(html,/Destino merge \(default\/outro\/\?\)/);
  assert.match(html,/<td class="n">1\/1\/1<\/td><td class="n">1\.0<\/td>/);
  assert.match(html,/apenas a integração confirmada no ramo por defeito/);
  assert.match(html,/Consumo conhecido por modelo do recibo/);
  assert.match(html,/<td>mA<\/td><td class="n">2<\/td><td class="n">1<\/td><td class="n">\$0\.80<\/td><td class="n">–<\/td>/);
  assert.match(html,/<td>mB<\/td><td class="n">1<\/td><td class="n">0<\/td><td class="n">\$0\.20<\/td>/);
  assert.match(html,/não apenas o modelo vencedor/);
});
test("unavailable or malformed data never throws nor shows zero for unknown",()=>{
  assert.match(render(null),/Métricas indisponíveis/);
  const html=render({baseline:{by_repo_model:[null,{repo:"<b>",model:"m",first_pass:{rate:"x"},cost:{}}]},current:{},comparison:null});
  assert.doesNotMatch(html,/<b>|NaN|undefined/);
  assert.match(html,/0\/0 · –/);
  assert.match(html,/Atual: sem jobs/);
  assert.match(html,/<td class="n">–<\/td><td class="n">–<\/td>/,"missing branch evidence is not zero");
});

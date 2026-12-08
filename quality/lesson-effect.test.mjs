import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";
const source=readFileSync(new URL("../ui/p.js",import.meta.url),"utf8").replace(/\r\n/g,"\n");
const start=source.indexOf("  const lessonEffectHtml = ");
const end=source.indexOf("  const costs = async",start);
assert.ok(start>=0 && end>start);
const esc=s=>String(s??"").replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"})[c]);
const render=e=>runInNewContext(source.slice(start,end)+"\nlessonEffectHtml(e);",{e,esc,Number,Math,Array});
test("comparable groups show the difference; small ones say insufficient",()=>{
  const html=render({min_samples:5,comparisons:[
    {repo:"o/r",model:"codex:",process:"non_staged",comparable:true,acceptance_difference:0.4,unknown_exposure:2,
     with_lessons:{samples:5,acceptance_rate:0.8,verification_failures:1,review_rejections:0},
     without_lessons:{samples:5,acceptance_rate:0.4,verification_failures:1,review_rejections:1}},
    {repo:"o/r",model:"cc:sonnet",comparable:false,acceptance_difference:null,with_lessons:{samples:1,acceptance_rate:1},without_lessons:{samples:1,acceptance_rate:0}}]});
  assert.match(html,/\+40 p\.p\./);
  assert.match(html,/amostra insuficiente/);
  assert.match(html,/5 · 80% aprovadas · 1 falhas de verificação/);
  assert.match(html,/Associação observada, não efeito causal/);
  assert.match(html,/pelo menos 5 amostras/);
  assert.match(html,/não staged/);
  assert.match(html,/<td>desconhecido<\/td>/);
});
test("unavailable or malformed data never throws or claims an effect",()=>{
  assert.match(render(null),/Medição indisponível/);
  assert.match(render({comparisons:[]}),/Sem amostras concluídas/);
  const html=render({comparisons:[null,{repo:"<b>",model:"m",comparable:true,acceptance_difference:"x"}]});
  assert.doesNotMatch(html,/<b>|p\.p\./);
});

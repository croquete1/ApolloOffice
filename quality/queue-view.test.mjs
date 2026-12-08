import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";
const source=readFileSync(new URL("../ui/p.js",import.meta.url),"utf8").replace(/\r\n/g,"\n");
const start=source.indexOf("  const queueReasons = ");
const end=source.indexOf("  const queue = async",start);
assert.ok(start>=0 && end>start);
const esc=s=>String(s??"").replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"})[c]);
const render=v=>runInNewContext(source.slice(start,end)+"\nqueueHtml(v);",{v,esc,Number,Math,Array,String,Date});
test("queue names the next eligible job and explains every block",()=>{
  const html=render({next:2,total:3,draining:false,providers:[{id:"cc",state:"cooldown",until:0}],jobs:[
    {id:2,repo:"o/b",kind:"fix",st:"ready",priority:3,manual_priority:0,eligible:true,blocked:[],age_ms:120000,attempts:0,fixer_ms:null},
    {id:3,repo:"o/c",kind:"fix",st:"ready",priority:3,eligible:false,blocked:[{reason:"retry_cooldown",until:0,detail:"provider cooldown"}],attempts:1,last_outcome:"rejected",fixer_ms:3000},
    {id:4,repo:"o/c",kind:"fix",st:"ready",priority:3,eligible:false,blocked:[{reason:"dependencies_pending",jobs:[1]}]}]});
  assert.match(html,/Próxima tarefa elegível:<\/b> #2/);
  assert.match(html,/<b>próxima<\/b>/);
  assert.match(html,/bloqueada: em espera até .* · provider cooldown/);
  assert.match(html,/aguarda dependências #1/);
  assert.match(html,/fixer desconhecido/);
  assert.match(html,/fixer 3 s/);
  assert.match(html,/repro desconhecido · fixer 3 s · review desconhecido/);
  assert.match(html,/cc cooldown/);
  assert.match(html,/verificados só na admissão/);
});
test("missing or malformed data is unknown, escaped, and never throws",()=>{
  assert.match(render(null),/estado desconhecido/);
  assert.match(render({jobs:"x"}),/estado desconhecido/);
  const html=render({next:null,total:1,providers:"x",jobs:[{id:"<b>",repo:"<i>",eligible:false,blocked:[null,1,{reason:"<s>"}],age_ms:-5}]});
  assert.doesNotMatch(html,/<b>#<b>|<i>|<s>/);
  assert.match(html,/Idade desconhecido/);
  assert.match(html,/Próxima tarefa elegível:<\/b> nenhuma/);
  assert.match(render({next:null,draining:true,total:0,jobs:[]}),/nenhuma \(drenagem\)[\s\S]*Fila vazia/);
});
test("pause, truncation and reconciling Hunter results are stated, not hidden",()=>{
  const html=render({next:null,total:60,eligible_total:0,paused:["fixer"],reconciling_hunter_results:2,jobs:[
    {id:1,repo:"o/a",kind:"fix",st:"ready",eligible:false,blocked:[{reason:"paused",lanes:["fixer"]}],phase_ms:{fixer:null}}]});
  assert.match(html,/nenhuma \(em pausa\)/);
  assert.match(html,/0 elegíveis/);
  assert.match(html,/listadas as primeiras 1; elegibilidade avaliada em todas/);
  assert.match(html,/2 resultado\(s\) do Hunter em reconciliação/);
  assert.match(html,/em pausa \(fixer\)/);
});

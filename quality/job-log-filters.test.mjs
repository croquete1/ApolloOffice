import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";
const source=readFileSync(new URL("../ui/p.js",import.meta.url),"utf8");
const start=source.indexOf("  // Task drawer logs only:");
const end=source.indexOf("  const job = async",start);
assert.ok(start>=0 && end>start);
const events=[{t:0,w:"fixer",m:"Build FAILED\nline 2"},{t:1,w:"ci",m:"Build passed"},{t:2,w:"ci",m:"<script>"}];
function fixture(runtime={}){
  const nodes=Object.fromEntries(["jobLogWorker","jobLogSearch","jobLogWrap","jobLogRows","jobLogCount","jobLogRefresh","jobLogStatus"].map(k=>[k,{value:"",checked:true,disabled:false,classList:{toggle(name,on){this[name]=on;}}}]));
  const esc=v=>String(v??"").replaceAll("&","&amp;").replaceAll("<","&lt;").replaceAll(">","&gt;").replaceAll('"',"&quot;");
  const fn=runInNewContext("(()=>{"+source.slice(start,end)+";return {filterJobLogs,jobLogPanel,bindJobLogs};})()",{esc,$:id=>nodes[id],...runtime});
  return {fn,nodes};
}
test("search and worker filters combine, ignoring case and surrounding whitespace",()=>{
  const {fn}=fixture();
  assert.equal(fn.filterJobLogs(events,"ci"," BUILD ").length,1);
  assert.equal(fn.filterJobLogs(events,"fixer","failed").length,1);
  assert.equal(fn.filterJobLogs(events,"","").length,3);
  assert.equal(fn.filterJobLogs(events,"ci","missing").length,0);
});
test("drawer controls update counts, escape content and toggle wrapping",()=>{
  const {fn,nodes}=fixture();
  assert.match(fn.jobLogPanel(events),/value="fixer"/);
  fn.bindJobLogs(events);
  assert.equal(nodes.jobLogCount.textContent,"3 de 3 mensagens recebidas");
  assert.match(nodes.jobLogRows.innerHTML,/&lt;script&gt;/);
  nodes.jobLogWorker.value="ci"; nodes.jobLogWorker.onchange();
  assert.equal(nodes.jobLogCount.textContent,"2 de 3 mensagens recebidas");
  nodes.jobLogSearch.value="missing";nodes.jobLogSearch.oninput();
  assert.match(nodes.jobLogRows.innerHTML,/Sem mensagens/);
  nodes.jobLogWrap.checked=false;nodes.jobLogWrap.onchange();
  assert.equal(nodes.jobLogRows.classList["job-log-nowrap"],true);
});

test("refresh preserves filters, wrap and prior logs on failure",async()=>{
  const {fn,nodes}=fixture();
  let next=[{t:3,w:"ci",m:"new <script>"}], fail=false;
  fn.bindJobLogs(events,async()=>{if(fail)throw Error("network");return next;});
  nodes.jobLogWorker.value="ci";nodes.jobLogSearch.value="new";nodes.jobLogWrap.checked=false;
  await nodes.jobLogRefresh.onclick();
  assert.equal(nodes.jobLogCount.textContent,"1 de 1 mensagens recebidas");
  assert.match(nodes.jobLogRows.innerHTML,/&lt;script&gt;/);
  assert.equal(nodes.jobLogWorker.value,"ci");
  assert.equal(nodes.jobLogSearch.value,"new");
  assert.equal(nodes.jobLogRows.classList["job-log-nowrap"],true);
  fail=true;await nodes.jobLogRefresh.onclick();
  assert.match(nodes.jobLogRows.innerHTML,/&lt;script&gt;/);
  assert.match(nodes.jobLogStatus.textContent,/Mantido/);
  fail=false;next=[{t:4,w:"fixer",m:"another"}];
  await nodes.jobLogRefresh.onclick();
  assert.match(nodes.jobLogWorker.innerHTML,/value="ci"/);
  assert.equal(nodes.jobLogCount.textContent,"0 de 1 mensagens recebidas");
});
test("refresh deduplicates in-flight requests and ignores a replaced drawer",async()=>{
  const {fn,nodes}=fixture();
  let resolve, calls=0;
  fn.bindJobLogs(events,()=>{calls++;return new Promise(r=>{resolve=r;});});
  const previous=nodes.jobLogRows;
  const pending=nodes.jobLogRefresh.onclick();
  await nodes.jobLogRefresh.onclick();
  assert.equal(calls,1);
  nodes.jobLogRows={innerHTML:"new drawer"};
  resolve([{t:4,w:"ci",m:"stale result"}]);
  await pending;
  assert.equal(nodes.jobLogRows.innerHTML,"new drawer");
  assert.doesNotMatch(previous.innerHTML,/stale result/);
  assert.equal(nodes.jobLogRefresh.disabled,false);
});

test("log refresh opts out of global authentication reload and preserves the default for other reads",async()=>{
  const apiSource=readFileSync(new URL("../ui/o.js",import.meta.url),"utf8");
  const from=apiSource.indexOf("  const get = async"),to=apiSource.indexOf("  const post = async",from);
  assert.ok(from>=0 && to>from);
  let reloads=0;
  const get=runInNewContext("(()=>{"+apiSource.slice(from,to)+";return get;})()",{
    fetch:async()=>({status:401,json(){throw Error("unexpected JSON read");}}),
    location:{reload(){reloads++;}}
  });
  const loaderStart=source.indexOf("    const loadEvents = async");
  const loaderEnd=source.indexOf("    const logs = jobLogPanel",loaderStart);
  assert.ok(loaderStart>=0 && loaderEnd>loaderStart);
  const loadEvents=runInNewContext("(()=>{"+source.slice(loaderStart,loaderEnd)+";return loadEvents;})()",{get,id:1,dr:{hidden:false},cur:"job",jid:1});
  const {fn,nodes}=fixture();
  fn.bindJobLogs(events,loadEvents);
  await nodes.jobLogRefresh.onclick();
  assert.equal(reloads,0);
  assert.match(nodes.jobLogStatus.textContent,/Sessão expirada/);
  assert.equal(nodes.jobLogCount.textContent,"3 de 3 mensagens recebidas");
  await assert.rejects(get("/api/state"),/login/);
  assert.equal(reloads,1);
});

test("log rows use one formatter per populated render and preserve exact date and escape behaviour",()=>{
  let formatters=0, localeCalls=0;
  class ObservedDate extends Date {
    toLocaleTimeString(...args){localeCalls++;return super.toLocaleTimeString(...args);}
  }
  const runtime={Date:ObservedDate,Intl:{DateTimeFormat:function(...args){formatters++;return new Intl.DateTimeFormat(...args);}}};
  const {fn,nodes}=fixture(runtime);
  const dates=[Date.UTC(2026,0,1,0,0),Date.UTC(2026,2,29,1,0),Date.UTC(2026,9,25,1,0),"2026-12-29T18:42:00Z",null,true,"not a date",undefined];
  const rows=Array.from({length:80},(_,i)=>({t:dates[i%dates.length],w:i%2?"ci":"fixer",m:`line <&> ${i} ação`}));
  const escape=v=>String(v??"").replaceAll("&","&amp;").replaceAll("<","&lt;").replaceAll(">","&gt;").replaceAll('"',"&quot;");
  const expected=items=>items.map(e=>`<div><span class="tm">${escape(new Date(e.t).toLocaleTimeString("en-GB",{hour:"2-digit",minute:"2-digit"}))}</span><span>${escape(e.w)}</span><span>${escape(e.m)}</span></div>`).join("");
  fn.bindJobLogs(rows);
  assert.equal(nodes.jobLogRows.innerHTML,expected(rows));
  assert.equal(formatters,1);
  assert.equal(localeCalls,20); // invalid dates retain the old invalid-date behaviour
  nodes.jobLogWorker.value="ci";nodes.jobLogWorker.onchange();
  assert.equal(nodes.jobLogRows.innerHTML,expected(rows.filter(e=>e.w==="ci")));
  assert.equal(formatters,2); // a fresh formatter observes the active timezone
  assert.equal(localeCalls,30);
  nodes.jobLogSearch.value="absent";nodes.jobLogSearch.oninput();
  assert.equal(formatters,2);
  assert.match(nodes.jobLogRows.innerHTML,/Sem mensagens/);
});

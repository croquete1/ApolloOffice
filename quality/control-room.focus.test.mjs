// node --test quality/control-room.focus.test.mjs
// Execute the actual list renderer with a minimal focus-aware DOM.
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";

const full = readFileSync(new URL("../ui/control-room.js", import.meta.url), "utf8");
const from = full.indexOf("  const rowHTML = (label, caption, badge");
const to = full.indexOf("  const renderRepos = (s) =>", from);
assert.ok(from !== -1 && to > from);
const implementation = full.slice(from, to);

function scene() {
  const document = {activeElement:null};
  const elements = {};
  const createList = (id) => {
    let html = "";
    const rows = [];
    const el = {
      id,
      querySelectorAll(selector) {
        const key = selector.includes("data-job") ? "data-job" : "data-pr-url";
        return rows.filter((row) => row.hasAttribute(key));
      },
      get innerHTML(){return html},
      set innerHTML(value) {
        html = value;
        rows.length = 0;
        for (const match of value.matchAll(/<button\s+[^>]*data-(job|pr-url)="([^"]+)"/g)) {
          const key = "data-" + match[1], val = match[2];
          const row = {
            getAttribute(attr){return attr===key ? val : null},
            hasAttribute(attr){return attr===key},
            matches(selector){return selector.includes("[" + key + "]")},
            closest(selector){return selector.includes("#" + id) ? el : null},
            focus(){document.activeElement=this}
          };
          rows.push(row);
        }
      },
      get rows(){return rows}
    };
    elements[id]=el;
  };
  createList("aoTasksList");
  createList("aoPRList");
  createList("aoEventList");
  elements.aoIssueSummary={textContent:""};
  elements.aoIssueList={innerHTML:""};
  elements.aoStewardSummary={textContent:""};
  elements.aoIssues={innerHTML:""};
  for (const id of ["aoMetricQueue","aoMetricQueueLabel","aoMetricPR","aoMetricDone","aoTasks","aoPulls",
    "aoTaskSummary","aoPRSummary","aoActivitySummary","aoTaskFilter"]) {
    elements[id]={textContent:"",focus(){document.activeElement=this}};
  }
  elements.aoMetricQueueBar={hidden:true,firstElementChild:{style:{}}};
  elements.aoMetricPRSub={hidden:true};
  elements.aoBell={
    dot: {hidden:true},
    setAttribute(name,value){assert.equal(name,"aria-label");this.label=value},
    querySelector(selector){assert.equal(selector,".ao-bell-dot");return this.dot}
  };
  const formatNum = (n)=>String(n);
  const safeArray = (v)=>Array.isArray(v)?v:[];
  const escapeHTML = (v)=>String(v ?? "").replace(/[&<>"]/g, c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;"}[c]));
  const datum=()=> "10:00";
  const taskFilterInput={value:"",addEventListener(){}};
  const names = {};
  const stageLabels={fix:"Correção",ci:"Testes",approve:"Aprovação"};
  const byId=(id)=>elements[id];
  const A = {workLabel:(kind)=>kind || "other"};
  const context = {A,document,formatNum,safeArray,escapeHTML,datum,names,stageLabels,byId,taskFilterInput,
    pct:(value)=>value, stageProgress:{fix:58,review:84},
    projectName:(repo)=>String(repo).split("/").at(-1),
    prBadge:(_s,p)=>({t:p.st,tone:""}),
    isoDate:(v)=>new Date(v).toISOString()};
  const block = "(() => { let selectedRepo='', lastListSignature='', taskFilterText='', snapshot=null, listDialogData={};" +
    " const countsForRepo=(s)=>s.n, countTotals=(s)=>({active:(s.n?.fix||0)+(s.n?.approve||0),done:s.n?.done||0}); " +
    implementation + " return {renderLists,dialog:()=>listDialogData,filter:value=>{taskFilterText=value}}; })()";
  const api = runInNewContext(block, context);
  const state=(q,pr=[],pr_steward={})=>({q,pr,n:{fix:q.length,done:0},ev:[],pr_steward});
  return {api,state,document,elements};
}

test("decision notice and list show changes beyond the preview even when the visible rows do not change",()=>{
  const {api,state,elements}=scene();
  const s=state([{id:1,title:"Correção",repo:"a/r",st:"fix"}]);
  s.n.approve=1;
  api.renderLists(s);
  assert.equal(elements.aoBell.dot.hidden,false);
  assert.match(elements.aoBell.label,/1 decisão pendente/);
  assert.equal(api.dialog().tasks.count,"1 de 2");
  api.filter("sem correspondência");
  api.renderLists(s);
  assert.equal(api.dialog().tasks.count,"0 de 2");
  assert.match(api.dialog().tasks.html,/Sem correspondências na lista recebida/);
  assert.equal(elements.aoBell.dot.hidden,false);
  s.n.approve=2;
  api.renderLists(s);
  assert.match(elements.aoBell.label,/2 decisões pendentes/);
  assert.equal(api.dialog().tasks.count,"0 de 3");
  api.filter("");
  s.n.approve=0;
  api.renderLists(s);
  assert.equal(elements.aoBell.dot.hidden,true);
  assert.match(elements.aoBell.label,/Sem decisões pendentes/);
  assert.equal(api.dialog().tasks.count,"1");
});

test("focused task is restored after a different item changes",()=>{
  const h=scene();
  h.api.renderLists(h.state([{id:42,title:"A",repo:"owner/repo",st:"fix"}]));
  const old=h.elements.aoTasksList.rows[0];
  old.focus();
  h.api.renderLists(h.state([{id:42,title:"A updated",repo:"owner/repo",st:"fix"}]));
  assert.notEqual(h.document.activeElement,old);
  assert.equal(h.document.activeElement.getAttribute("data-job"),"42");
});

test("when an item disappears focus returns to its section",()=>{
  const h=scene();
  h.api.renderLists(h.state([{id:18,title:"A",repo:"owner/repo",st:"fix"}]));
  h.elements.aoTasksList.rows[0].focus();
  h.api.renderLists(h.state([]));
  assert.equal(h.document.activeElement,h.elements.aoTasks);
});

test("focused pull request survives unrelated live updates",()=>{
  const h=scene();
  const pr={repo:"owner/repo",num:12,title:"PR",st:"open",url:"https://github.com/owner/repo/pull/12"};
  h.api.renderLists(h.state([], [pr]));
  h.elements.aoPRList.rows[0].focus();
  h.api.renderLists(h.state([{id:1,title:"Other",repo:"owner/repo",st:"fix"}],[pr]));
  assert.equal(h.document.activeElement.getAttribute("data-pr-url"),pr.url);
});

test("unfocused lists do not capture focus from sidebar",()=>{
  const h=scene();
  const sidebar={};
  h.document.activeElement=sidebar;
  h.api.renderLists(h.state([{id:1,title:"One",repo:"x",st:"fix"}]));
  h.api.renderLists(h.state([{id:2,title:"Two",repo:"x",st:"fix"}]));
  assert.equal(h.document.activeElement,sidebar);
});

test("steward summary reports the full backlog instead of its 40-row preview",()=>{
  const h=scene();
  const prs=Array.from({length:40},(_,index)=>({repo:"owner/repo",num:index+1,title:"PR",priority:index,url:"https://github.com/owner/repo/pull/"+(index+1)}));
  h.api.renderLists(h.state([],[],{total:112,blocked:108,prs}));
  assert.equal(h.elements.aoStewardSummary.textContent,"112 abertas · 108 por tratar");
  assert.equal((h.elements.aoIssues.innerHTML.match(/data-pr-url=/g) || []).length,6);
});

test("linked PR stage survives task filtering and follows live changes",()=>{
  const h=scene();
  const pr={repo:"a/r",num:42,title:"PR",st:"open"};
  const job={id:1,repo:"a/r",kind:"fix",num:7,pr:"42",title:"Bug",st:"review"};
  h.api.filter("absent");
  h.api.renderLists(h.state([job],[pr]));
  assert.equal(h.elements.aoMetricPRSub.hidden,false);
  assert.match(h.elements.aoPRList.innerHTML,/Em revisão/);
  job.st="ci";
  h.api.renderLists(h.state([job],[pr]));
  assert.equal(h.elements.aoMetricPRSub.hidden,true);
  assert.match(h.elements.aoPRList.innerHTML,/Testes/);
});

test("review wins over CI only for the same repository and open PR",()=>{
  const h=scene();
  const pr={repo:"a/r",num:42,title:"PR",st:"open"};
  const job={id:1,repo:"a/r",kind:"rebase",num:42,title:"Bug",st:"ci"};
  const review={...job,id:2,kind:"review",st:"review"};
  h.api.renderLists(h.state([job,review],[pr]));
  assert.match(h.elements.aoPRList.innerHTML,/Em revisão/);
  h.api.renderLists(h.state([{...review,repo:"b/r"},{...job,kind:"fix",pr:73}],[pr]));
  assert.match(h.elements.aoPRList.innerHTML,/Aberto/);
  h.api.renderLists(h.state([review],[{...pr,st:"merged"}]));
  assert.equal(h.elements.aoMetricPRSub.hidden,true);
});

test("40 open PRs do not trigger repeated scans of 60 jobs",()=>{
  const h=scene();
  let reads=0;
  const jobs=Array.from({length:60},(_,id)=>({
    id,repo:"a/r",kind:"review",st:"review",title:"Review",
    get num(){reads++;return id+101},
    get pr(){reads++;return id+101}
  }));
  const prs=Array.from({length:40},(_,i)=>({repo:"a/r",num:i+1,title:"PR",st:"open"}));
  h.api.renderLists(h.state(jobs,prs));
  assert.equal(h.elements.aoMetricPRSub.hidden,true);
  // Allow indexing, snapshot serialization and task labels, independent of PR count.
  assert.ok(reads<=6*jobs.length,`Unexpected job number reads: ${reads}`);
});

test("the PR dialog counts closed rows too while the overview counts open rows", () => {
  const {api, state, elements} = scene();
  const open = {repo:"owner/repo",num:1,title:"First",st:"open",url:"https://github.com/owner/repo/pull/1"};
  const closed = {...open,num:2,title:"Second",st:"closed",url:"https://github.com/owner/repo/pull/2"};
  api.renderLists(state([], [open, closed]));
  assert.equal(elements.aoPRSummary.textContent, "1");
  assert.equal(api.dialog().prs.count, "2");
  assert.match(api.dialog().prs.html, /Second/);
  api.renderLists(state([], [closed]));
  assert.equal(elements.aoPRSummary.textContent, "0");
  assert.equal(api.dialog().prs.count, "1");
  assert.doesNotMatch(api.dialog().prs.html, /First/);
  api.renderLists(state([]));
  assert.equal(api.dialog().prs.count, "0");
});

test("history reflects changes outside the eight-row preview", () => {
  const h = scene();
  const s = h.state([]);
  s.ev = Array.from({length: 9}, (_, i) => ({t: 1000, w: "ci", m: "event-" + i}));
  h.api.renderLists(s);
  assert.equal(h.elements.aoActivitySummary.textContent, "8");
  assert.equal(h.api.dialog().activity.count, "9");
  assert.match(h.api.dialog().activity.html, /event-8/);
  s.ev[8].m = "changed-tail";
  h.api.renderLists(s);
  assert.match(h.api.dialog().activity.html, /changed-tail/);
  assert.doesNotMatch(h.api.dialog().activity.html, /event-8/);
});

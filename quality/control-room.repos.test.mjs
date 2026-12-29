// node --test quality/control-room.repos.test.mjs
// Verify keyboard focus survives repository-filter selection and DOM replacement.
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";

const source=readFileSync(new URL("../ui/control-room.js",import.meta.url),"utf8");
const from=source.indexOf("  const renderRepos = (s) =>");
const to=source.indexOf("  // Unlike the limited queue preview",from);
assert.ok(from>=0 && to>from);
const implementation=source.slice(from,to);

function fixture() {
  const document={activeElement:null};
  const wrap={
    children:[],
    replaceChildren(){this.children=[]},
    contains(node){return this.children.includes(node)},
    appendChild(node){this.children.push(node)},
    querySelectorAll(selector){
      assert.equal(selector,".ao-repo-item");
      return this.children.filter(n=>n.className?.includes("ao-repo-item"));
    }
  };
  const selector={
    children:[],value:"",handlers:{},dataset:{},
    replaceChildren(){this.children=[]},
    add(option){this.children.push(option)},
    appendChild(node){this.children.push(node)},
    addEventListener(event,handler){this.handlers[event]=handler},
    get options(){return this.children}
  };
  document.createElement=(tag)=>({
    tagName:tag, dataset:{}, className:"", textContent:"", value:"", handlers:{},
    addEventListener(event,handler){this.handlers[event]=handler},
    focus(){document.activeElement=this},
    click(){this.focus();this.handlers.click?.()},
  });
  const mock=runInNewContext("(() => {" +
    " let lastRepoSignature='',selectedRepo='',snapshot=null;"+
    " const byId=(id)=>{if(id==='aoRepos')return __wrap;if(id==='aoRepoFilter')return __selector;if(id==='aoProjectCount')return {textContent:''};throw Error(id)};"+
    " const safeArray=(v)=>Array.isArray(v)?v:[];"+
    " const formatNum=(n)=>String(Number(n||0));"+
    " const escapeHTML=(value)=>String(value??'').replace(/[&<>\"]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;'}[c]));"+
    " const countsForRepo=()=>({});const renderLists=()=>{};const renderPipeline=()=>{};const renderOfficeCheck=()=>{};"+
    " const renderStagedPipeline=()=>{};"+implementation+
    " return {renderRepos, setSnapshot(s){snapshot=s}}; })()",
    {document,__wrap:wrap,__selector:selector,Option:function(label,value){return {label,value}}});
  const state=(repos)=>({q:repos.map((repo)=>({repo})),pr:[],dn:[]});
  return {document,wrap,selector,mock,state};
}

test("repository switch keeps keyboard focus on the newly selected filter",()=>{
  const h=fixture();const s=h.state(["owner/one","owner/two"]);
  h.mock.setSnapshot(s);h.mock.renderRepos(s);
  assert.ok(h.selector.options.some(x=>x.value==="owner/one"));
  const first=h.wrap.children.find(x=>x.dataset.repo==="owner/one");
  first.focus();
  const second=h.wrap.children.find(x=>x.dataset.repo==="owner/two");
  second.click();
  assert.equal(h.document.activeElement.dataset.repo,"owner/two");
  assert.match(h.document.activeElement.className,/is-selected/);
});

test("an unchanged server snapshot does not replace focused filter buttons",()=>{
  const h=fixture();const s=h.state(["owner/one"]);
  h.mock.setSnapshot(s);h.mock.renderRepos(s);
  const current=h.wrap.children[0];current.focus();
  h.mock.renderRepos(s);
  assert.equal(h.document.activeElement,current);
});

test("repository list merges sources and keeps the first configuration", () => {
  const h = fixture();
  const s = h.state(["owner/z", "owner/a", "owner/z"]);
  s.rp = [{repo:"owner/z", on_:false}, {repo:"owner/z", on_:true}];
  s.dn = ["owner/b"];
  s.pr = [{repo:"owner/b"}, {repo:"owner/c"}];
  h.mock.renderRepos(s);
  assert.deepEqual(h.wrap.children.map(node => node.dataset.repo),
    ["owner/a", "owner/b", "owner/c", "owner/z"]);
  assert.doesNotMatch(h.wrap.children.at(-1).innerHTML, /is-enabled/);
});

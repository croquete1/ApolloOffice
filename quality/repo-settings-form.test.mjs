import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {runInNewContext} from "node:vm";
const source=readFileSync(new URL("../ui/p.js",import.meta.url),"utf8").replace(/\r\n/g,"\n");

test("repository controls are unique and revocation preserves unsaved settings",()=>{
  const begin=source.indexOf("  const repos = async");
  const end=source.indexOf('    if (!diagnostics',begin);
  assert.ok(begin>=0 && end>begin);
  const form=source.slice(begin,end);
  for(const name of ["auto_merge","local_merge","steward_repair","steward_close","auto_recover_drops"]){
    assert.equal(form.split('tg("'+name+'",').length,2,name);
  }
  const fvStart=source.indexOf("  const fv = ");
  const fvEnd=source.indexOf("  const usd =",fvStart);
  const fields=[
    {name:"steward_repair",type:"checkbox",checked:false},
    {name:"auto_merge",type:"checkbox",checked:true},
    {name:"rules",type:"textarea",value:"unsaved edit"}
  ];
  const values=runInNewContext(source.slice(fvStart,fvEnd)+"fv(form)",{form:{querySelectorAll:()=>fields}});
  assert.equal(values.steward_repair,false);
  assert.equal(values.auto_merge,true);
  assert.equal(values.rules,"unsaved edit");
});

test("the removed CodeRabbit integration has no controls or requests left",()=>{
  assert.doesNotMatch(source,/coderabbit/i);
  assert.doesNotMatch(source,/data-cr-/);
});

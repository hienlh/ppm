// Paired contract for the Assistant's project tools (project_add, project_update, project_remove) against the pinned TypeScript.
// Regression assertions, each also compared step by step with the reference:
//  - private data / path confinement: a drive, the home folder or what holds it, PPM's own folder, a credential store and the
//    home's application-state area are refused before anyone is asked (no card), as are a relative path, a missing folder, a
//    file, a folder another project already holds and a name PPM keeps for itself;
//  - matching approvals: the card names exactly what runs (the folder whole, never cut), only an Allow changes anything, a
//    Deny or a stopped turn leaves the list as it was, and a project that moved while the card waited is left alone;
//  - Full mode: a user-started turn needs no card, the eleventh action of a turn asks again.
import assert from "node:assert/strict";
import {mkdirSync,writeFileSync} from "node:fs";
import {assertNoCard,runPaired} from "./p8-assistant-tools-lib.mjs";

const H=process.env.HOME;
const P=H+"/proj";

await runPaired("Assistant project tools",async kit=>{
  const {call,rec,mode,turn,tool,refusals}=kit;
  const ppmDir=kit.label==="rust"?process.env.PPM_RS_HOME:process.env.PPM_HOME;
  for(const dir of ["alpha/.git","beta","gamma","delta","epsilon","zeta","eta"])mkdirSync(P+"/"+dir,{recursive:true});
  mkdirSync(H+"/.ssh",{recursive:true});mkdirSync(H+"/.config/app",{recursive:true});
  mkdirSync(ppmDir+"/uploads",{recursive:true});
  writeFileSync(P+"/afile","x");
  const long=P+"/"+"long".repeat(60);mkdirSync(long,{recursive:true});

  const projects=async()=>((await call("GET","/api/projects"))[1].data??[]).map(p=>({name:p.name,path:p.path,color:p.color??null}));
  const add=(input,onCard)=>turn(tool("project_add",input),onCard);
  const update=(input,onCard)=>turn(tool("project_update",input),onCard);
  const remove=(input,onCard)=>turn(tool("project_remove",input),onCard);

  assert.equal(await mode("ask"),200);
  rec("projects at the start",await projects());

  // project_add: the card names the folder whole; only Allow registers it.
  const added=await add({path:P+"/alpha"});
  assert.equal(added.cards.length,1);
  assert.deepEqual(added.cards[0].input,{path:P+"/alpha",name:"alpha"});
  rec("add: allow",added);
  rec("add: after allow",await projects());
  rec("add: named",await add({path:P+"/beta",name:"  second  "}));
  rec("add: after named",await projects());
  const denied=await add({path:P+"/gamma"},()=>false);
  assert.equal(denied.cards.length,1);
  rec("add: deny",denied);
  rec("add: after deny",await projects());
  rec("add: stopped while the card waits",{...(await add({path:P+"/gamma"},()=>"cancel")),done:undefined});
  rec("add: after stopped",await projects());
  const longCard=await add({path:long,name:"long"},()=>false);
  assert.equal(longCard.cards[0].summary.facts[0].value,long,"the folder is shown whole, never cut");
  rec("add: a long folder is shown whole",longCard);
  rec("add: registered while the card waited",await add({path:P+"/gamma"},async()=>{await call("POST","/api/projects",{path:P+"/gamma"});return true;}));
  rec("add: after registered elsewhere",await projects());
  rec("add: a name taken while the card waited",await add({path:P+"/delta",name:"theirs"},async()=>{await call("POST","/api/projects",{path:P+"/zeta",name:"theirs"});return true;}));
  rec("add: after a name taken",await projects());

  // Folders and names that ask nobody.
  await refusals("add: refused","project_add",[
    ["no path",{}],
    ["blank path",{path:"  "}],
    ["relative path",{path:"proj/alpha"}],
    ["missing folder",{path:P+"/nowhere"}],
    ["a file",{path:P+"/afile"}],
    ["blank name",{path:P+"/epsilon",name:"  "}],
    ["name not text",{path:P+"/epsilon",name:5}],
    ["a whole drive",{path:"/"}],
    ["the home folder",{path:H}],
    ["a folder holding home",{path:"/scratch"}],
    ["PPM's own folder",{path:ppmDir}],
    ["inside PPM's own folder",{path:ppmDir+"/uploads"}],
    ["a credential store",{path:H+"/.ssh"}],
    ["the application-state area",{path:H+"/.config/app"}],
    ["dots do not leave the folder",{path:P+"/alpha/../../.ssh"}],
    ["already registered",{path:P+"/alpha/"}],
    ["name taken",{path:P+"/epsilon",name:"alpha"}],
  ],projects);
  // A name PPM keeps for itself is refused (by the tool or by the route behind it).
  for(const name of ["__assistant__","reorder"])rec("add: reserved name "+name,await add({path:P+"/epsilon",name}));
  rec("add: after reserved names",await projects());

  // project_update.
  const renamed=await update({project:"alpha",name:"alpha2"});
  assert.equal(renamed.cards.length,1);
  assert.deepEqual(renamed.cards[0].input,{project:"alpha",name:"alpha2"});
  rec("update: rename",renamed);
  rec("update: after rename",await projects());
  rec("update: colour",await update({project:"alpha2",color:"#AABBCC"}));
  rec("update: after colour",await projects());
  rec("update: clear colour",await update({project:"alpha2",color:null}));
  rec("update: clear colour with none",await update({project:"alpha2",color:"none"}));
  rec("update: move",await update({project:"alpha2",path:P+"/epsilon"}));
  rec("update: after move",await projects());
  rec("update: rename and move and colour",await update({project:"second",name:"third",path:P+"/eta",color:"#112233"}));
  rec("update: after all three",await projects());
  rec("update: deny",await update({project:"alpha2",name:"alpha3"},()=>false));
  rec("update: after deny",await projects());
  rec("update: stopped",{...(await update({project:"alpha2",name:"alpha3"},()=>"cancel")),done:undefined});
  rec("update: after stopped",await projects());
  rec("update: renamed while the card waited",await update({project:"alpha2",color:"#000000"},async()=>{
    await call("PATCH","/api/projects/alpha2",{name:"moved-away"});return true;
  }));
  rec("update: after renamed elsewhere",await projects());
  rec("update: name taken while the card waited",await update({project:"moved-away",name:"racer"},async()=>{
    await call("POST","/api/projects",{path:P+"/delta",name:"racer"});return true;
  }));
  rec("update: after a name taken",await projects());
  await refusals("update: refused","project_update",[
    ["no project",{name:"x"}],
    ["unknown project",{project:"nope",name:"x"}],
    ["the Assistant's own project",{project:"__assistant__",name:"x"}],
    ["a project named by its folder",{project:P+"/alpha",name:"x"}],
    ["nothing to change",{project:"moved-away"}],
    ["the same name",{project:"moved-away",name:"moved-away"}],
    ["name not text",{project:"moved-away",name:5}],
    ["name with a slash",{project:"moved-away",name:"a/b"}],
    ["name with a backslash",{project:"moved-away",name:"a\\b"}],
    ["name with a control character",{project:"moved-away",name:"a\nb"}],
    ["name too long",{project:"moved-away",name:"n".repeat(101)}],
    ["name taken",{project:"moved-away",name:"third"}],
    ["reserved name",{project:"moved-away",name:"reorder"}],
    ["reserved assistant name",{project:"moved-away",name:"__assistant__"}],
  ],projects);
  await refusals("update: refused folders and colours","project_update",[
    ["relative path",{project:"moved-away",path:"proj/beta"}],
    ["path not text",{project:"moved-away",path:5}],
    ["missing folder",{project:"moved-away",path:P+"/nowhere"}],
    ["a file",{project:"moved-away",path:P+"/afile"}],
    ["a whole drive",{project:"moved-away",path:"/"}],
    ["the home folder",{project:"moved-away",path:H}],
    ["a credential store",{project:"moved-away",path:H+"/.ssh"}],
    ["PPM's own folder",{project:"moved-away",path:ppmDir}],
    ["the application-state area",{project:"moved-away",path:H+"/.config/app"}],
    ["another project's folder",{project:"moved-away",path:P+"/gamma"}],
    ["colour not hex",{project:"moved-away",color:"red"}],
    ["colour short hex",{project:"moved-away",color:"#fff"}],
    ["colour a number",{project:"moved-away",color:5}],
  ],projects);

  // project_remove.
  const removed=await remove({project:"racer"},()=>false);
  assert.equal(removed.cards.length,1);
  rec("remove: deny",removed);
  rec("remove: after deny",await projects());
  rec("remove: stopped",{...(await remove({project:"racer"},()=>"cancel")),done:undefined});
  rec("remove: after stopped",await projects());
  rec("remove: removed while the card waited",await remove({project:"racer"},async()=>{await call("DELETE","/api/projects/racer");return true;}));
  rec("remove: allow",await remove({project:"theirs"}));
  rec("remove: after allow",await projects());
  await call("POST","/api/projects",{path:P+"/beta",name:P+"/delta"});
  rec("remove: a name that is another project's folder",await remove({project:P+"/delta"}));
  rec("remove: after a name that is a folder",await projects());
  await refusals("remove: refused","project_remove",[["no project",{}],["unknown project",{project:"nope"}],["the Assistant's own project",{project:"__assistant__"}]],projects);

  // Full mode: no card in a turn the user started; ten actions, then the next one asks.
  assert.equal(await mode("full"),200);
  const first=(await projects())[0].name;
  const quiet=await update({project:first,color:"#010203"});
  assertNoCard(quiet,"full mode");
  rec("full: no card",quiet);
  const twelve=await turn("seq "+JSON.stringify(Array.from({length:12},(_,i)=>["project_update",{project:first,color:"#0000"+String(10+i)}])));
  rec("full: the eleventh action of a turn asks",{cards:twelve.cards.map(c=>c.input),results:twelve.results.length,done:twelve.done});
  rec("full: after the cap",await projects());
  assert.equal(await mode("ask"),200);
  rec("ask again: card",await update({project:first,color:"#abcdef"}));
  rec("ask again: after",await projects());
  return kit.log;
});

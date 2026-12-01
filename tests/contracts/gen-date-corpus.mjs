// Writes ppm-server/src/design_crud/date_corpus.json: what Bun's Date.parse answers (ms, or null for NaN) for a fixed
// list of strings under several time zones. The Rust test `date_corpus` checks jsdate.rs against it.
// Run on a host with bun:  bun tests/contracts/gen-date-corpus.mjs   (it re-runs itself once per zone)
import {writeFileSync} from "node:fs";
const ZONES=["UTC","America/New_York","Asia/Kolkata","Australia/Lord_Howe","Europe/London","America/Sao_Paulo","Pacific/Apia","Asia/Kathmandu"];
const hand=`2026-12-01|2026-12-01T10:00|2026-12-01T10:00:00|2026-12-01 10:00|2026-12-01 10:00:00|2026-12-01t10:00|2026-12-01T10:00Z|2026-12-01T10Z|2026-12-01T10|2026-1-1|2026-1-01|2026-01-1|2026-1|2026|2026-13-01|2026-00-10|2026-02-30|2026-02-29|2024-02-29|2026-12-32|2026-12-01T25:00|2026-12-01T24:00|2026-12-01T24:00:01|2026-12-01T10:00:00,5Z|2026-12-01T10:00:00.Z|2026-12-01T10:00:00.5|2026-12-01T10:00:00.123456Z|2026-12-01T10:00:00+0700|2026-12-01T10:00:00+07|2026-12-01T10:00:00 +0700|2026-12-01 10:00:00 +07:00|2026-12-01T10:00:00 Z|2026-12-01T10:00:00z|2026-12-01T10:00:00GMT|2026-12-01 10:00 GMT|2026-12-01 10:00 UTC|2026-12-01 10:00 EST|2026-12-01 10:00 PST|2026-12-01 10:00 PDT|2026-12-01 10:00 UT|2026-12-01T10:00:00-00:00|Dec 1 2026|Dec 1, 2026|December 1, 2026|1 Dec 2026|1 December 2026|Tue Dec 01 2026|Tue, 01 Dec 2026 10:00:00 GMT|Tue Dec 01 2026 10:00:00 GMT+0700 (ICT)|Dec 1 2026 10:00|Dec 1 2026 10:00 PM|Dec 1 2026 10:00 AM|Dec 1 2026 12:00 AM|Dec 1 2026 12:00 PM|Dec 1 2026 13:00 PM|12/1/2026|12/01/2026|1/12/2026|13/1/2026|12/1/26|12/1/99|12/1/49|12/1/50|12/1/2026 10:00|12/1/2026 10:00:30 PM|2026/12/01|2026/12/01 10:00|2026/1/1|2026.12.01|12-1-2026|12-01-2026|01-12-26|1 Jan 70|1 Jan 49|1 Jan 50|Jan 1 99|Jan 1 100|Jan 1 1000|Jan 1 0|Jan 1 0000|Jan 1 -1|Dec|Dec 2026|2026 Dec 1|Dec 1|1 Dec|Decem 1 2026|Decx 1 2026|dec 1 2026|DEC 1 2026|Sept 1 2026|Sep 1 2026|Sept. 1 2026|10:00|10:00 Dec 1 2026|2026-12-01T10:00:00+7|2026-12-01T10:00:00+07:0|2026-12-01T10:00:00+24:00|2026-12-01T10:00:00+23:59|2026-12-01T10:00:00-23:59|2026-12-01T10:00:00+99:99|+002026-12-01T00:00:00Z|-000001-01-01T00:00:00Z|-000000-01-01T00:00:00Z|+275760-09-13T00:00:00.000Z|+275760-09-13T00:00:00.001Z|-271821-04-20T00:00:00.000Z|-271821-04-19T23:59:59.999Z|9999-12-31T23:59:59.999Z|0000-01-01T00:00:00Z|0001-01-01|0099-01-01|275760-09-13| 2026-12-01|2026-12-01 |2026-12-01\t|\n2026-12-01|2026-12-01T10:00:00Z |2026-12-01Z|2026-12-01+07:00|2026-12-01 Z|2026-12-01T10:00:00.1Z|2026-12-01T10:00:00.12Z|2026-12-01T10:00:00.1234Z|2026-12-01T10:00:60Z|2026-12-01T10:60:00Z|2026-12-01T10:00:00+00:00|2026-12-01T10:00:00+0000|Dec 1 2026 10:00:00 GMT+0700|Dec 1 2026 10:00:00 GMT+07:00|Dec 1 2026 10:00:00 +0700|Dec 1 2026 10:00:00 -0500|Dec 1 2026 10:00:00 UTC+7|Dec 1 2026 (comment) 10:00|Dec (x) 1 2026|2026-12-01T10:00:00.000+07:00|2026-12-01T10:00:00.000-08:00|2026-03-08T02:30:00|2026-03-08T02:30|2026-11-01T01:30:00|2026-03-29T01:30:00|2026-10-25T01:30:00|2026-04-05T02:15:00|2026-10-04T02:15:00|Mar 8 2026 02:30|Nov 1 2026 01:30|March 8, 2026 2:30 AM|12/1/2026 1:30 am|0|1|12|123|1234|12345|-1|-1234|1e3|Infinity|NaN|null|undefined|true| |T10:00|Z|2026-12-01T10:00:00ZZ|2026-12-01TT10:00|2026-12-01T10:00:00+07:00:00|20261201|20261201T100000Z|2026-W49-2|2026-335|Tuesday|Tue|Tue 2026|Tue Dec 1|Monday Dec 1 2026|Mon Dec 1 2026|Dec 1 2026 Tue|1 2 2026|1 2 3|2026 12 1|12 1 2026|2026 1 12|99 1 1|1 1 99|1 1 100|32 Dec 2026|31 Dec 2026|Dec 32 2026|Dec 31 2026 24:00|Dec 31 2026 23:59:60|-000000-01-01|-000000|-000001-01-01`.split("|");
let seed=20261201;const rnd=()=>{seed=(seed*1103515245+12345)&0x7fffffff;return seed/0x7fffffff;};
const pick=a=>a[Math.floor(rnd()*a.length)];
const MON=["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"],LONG=["January","February","March","April","May","June","July","August","September","October","November","December"],DAY=["Mon","Tue","Wed","Thu","Fri","Sat","Sun"];
const dates=[[2026,12,1],[2026,1,1],[2024,2,29],[2026,2,30],[1999,12,31],[2026,3,8],[2026,11,1],[2026,10,25],[2026,3,29],[2026,4,5],[2026,10,4],[2037,7,1],[2100,1,1],[1900,1,1],[1883,11,18],[1970,1,1],[2026,6,15],[2011,12,30],[2012,12,31],[2026,12,31],[1,1,1],[9999,12,31],[2026,9,27]];
const times=["","10:00","10:00:00","10:00:00.5","10:00:00.123","00:00","12:00","23:59:59","02:30","01:30","24:00","24:00:00","1:30","9:05:07","12:00 AM","12:30 PM","1:30 am","11:59:59 pm","13:00 PM","00:00 AM","2:30:15.250","23:59:60","10:00:00.1234567"];
const zs=["","","","Z","z","+07:00","-08:00","+0700","-0800","+05:30","+0530","+14:00"," GMT"," UTC"," UT"," EST"," PDT"," GMT+7"," GMT+0700"," UTC-5"," +0100"," (ICT)"," GMT+05:30"," Z"," CST","+00:00","-00:00","+7","+07"];
const p2=n=>String(n).padStart(2,"0");
const forms=[
  ([y,m,d],sep)=>String(y).padStart(4,"0")+"-"+p2(m)+"-"+p2(d)+sep,
  ([y,m,d],sep)=>y+"-"+m+"-"+d+sep,
  ([y,m,d],sep)=>m+"/"+d+"/"+y+sep,
  ([y,m,d],sep)=>p2(m)+"/"+p2(d)+"/"+p2(y%100)+sep,
  ([y,m,d],sep)=>y+"/"+p2(m)+"/"+p2(d)+sep,
  ([y,m,d],sep)=>MON[m-1]+" "+d+", "+y+sep,
  ([y,m,d],sep)=>LONG[m-1]+" "+d+" "+y+sep,
  ([y,m,d],sep)=>d+" "+MON[m-1]+" "+y+sep,
  ([y,m,d],sep)=>pick(DAY)+", "+p2(d)+" "+MON[m-1]+" "+y+sep,
  ([y,m,d],sep)=>pick(DAY)+" "+MON[m-1]+" "+p2(d)+" "+y+sep,
  ([y,m,d],sep)=>m+"-"+d+"-"+y+sep,
  ([y,m,d],sep)=>y+" "+MON[m-1]+" "+d+sep,
];
const random=[];
for(let i=0;i<3200;i++){
  const form=pick(forms),d=pick(dates),t=pick(times),z=pick(zs);
  const sep=t===""?"":pick([" ","T"," ","t",", "," at "]);
  random.push(form(d,sep)+t+z);
}
const inputs=[...new Set([...hand,...random])];
if(process.argv[2]){
  console.log(JSON.stringify(inputs.map(s=>{const v=Date.parse(s);return Number.isNaN(v)?null:v;})));
}else{
  const out={inputs,zones:{}};
  for(const tz of ZONES){
    const r=Bun.spawnSync([process.execPath,import.meta.path,"child"],{env:{...process.env,TZ:tz}});
    out.zones[tz]=JSON.parse(r.stdout.toString());
  }
  writeFileSync(import.meta.dir+"/../../ppm-server/src/design_crud/date_corpus.json",JSON.stringify(out));
  const ok=out.zones.UTC.filter(v=>v!==null).length;
  console.log(inputs.length+" inputs, "+ok+" parse under UTC");
}

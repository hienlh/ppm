// Runs only inside run-p1.sh's private namespace, before either listener starts.
import {Database} from "bun:sqlite";
if(process.env.PPM_HOME!=="/scratch/reference" || process.env.PPM_RS_HOME!=="/scratch/rust") throw Error("scratch homes required");
const {configService}=await import("/oracle/src/services/config.service.ts");
configService.load();
const ai=configService.get("ai");
ai.providers.claude.max_turns=1;
configService.set("ai",ai);
configService.save();
const init=Bun.spawnSync(["ppm-server","token"],{stdout:"ignore",stderr:"inherit",env:{...process.env,PPM_RS_DEV_DOORS:"1"}});
if(init.exitCode!==0)throw Error("Rust fixture initialization failed");
const db=new Database("/scratch/rust/ppm-rs.db");
db.run("INSERT OR REPLACE INTO settings VALUES ('ai',?)",[JSON.stringify({providers:{claude:{max_turns:1}}})]);
db.close();

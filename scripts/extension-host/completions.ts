import { ExtensionAiLimiter } from "../../src/services/extension-ai/extension-ai-limiter.ts";
import { isExtensionId, validateAiCompleteRequest } from "../../src/services/extension-ai/extension-ai-request.ts";
import { extractJson } from "../../src/services/extension-ai/json-extract.ts";
import { validateJson, formatProblems } from "../../src/services/extension-ai/json-schema-lite.ts";
import { OneShotError, oneShotCodeOf } from "../../src/providers/one-shot-error.ts";

type Frame = { type:string; id:number; method?:string; params?:any[]; result?:any; error?:string };
export class Completions {
  private limiter = new ExtensionAiLimiter();
  private calls = new Map<string,{owner:string; controller:AbortController; sent:boolean}>();
  private pending = new Map<number,(value:Frame)=>void>();
  constructor(private send:(frame:Frame)=>void, private reply:(frame:Frame)=>void) {}

  receive(frame:Frame):boolean {
    const resolve = this.pending.get(frame.id);
    if(frame.type!=="response" || !resolve) return false;
    this.pending.delete(frame.id);
    resolve(frame);
    return true;
  }

  async complete(frame:Frame) {
    const p = frame.params?.[0] ?? {};
    let release:undefined|(()=>void);
    let registered = false;
    try {
      if(!isExtensionId(p.extensionId)) throw new OneShotError("BAD_REQUEST","extensionId must be an extension id");
      if(typeof p.callId!=="string" || !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(p.callId) || this.calls.has(p.callId))
        throw new OneShotError("BAD_REQUEST","Invalid or duplicate callId");
      const request = validateAiCompleteRequest(p.request);
      const entry = {owner:p.extensionId,controller:new AbortController(),sent:false};
      registered = true;
      this.calls.set(p.callId,entry);
      release = await this.limiter.acquire(entry.owner,entry.controller.signal);
      const deadline = performance.now()+request.timeoutMs;
      const schema = request.jsonSchema;
      const rule = schema && "Answer with one JSON value that matches this JSON Schema, and nothing else:\n"+JSON.stringify(schema);
      const system = rule ? [request.system.trim() && request.system,rule].filter(Boolean).join("\n\n") : request.system;
      let prompt=request.prompt,inputTokens=0,outputTokens=0;
      for(let attempt=0;attempt<2;attempt++) {
        entry.controller.signal.throwIfAborted();
        const timeoutMs=Math.ceil(deadline-performance.now());
        if(timeoutMs<=0) throw new OneShotError("TIMEOUT","The call ran out of time");
        const response=await new Promise<Frame>(resolve=>{
          this.pending.set(frame.id,resolve);
          entry.sent=true;
          this.send({...frame,params:[{...p,request:{...request,prompt,system,timeoutMs}}]});
        });
        entry.sent=false;
        if(!response.result?.ok) {
          // TS `runWithSchema`: the provider's own BAD_JSON (the CLI gave up on the schema) is a miss, retried once.
          if(!schema || response.result?.error?.code!=="BAD_JSON") {this.reply(response);return;}
          if(attempt===1) throw new OneShotError("BAD_JSON","The answer did not fit the JSON Schema after one retry",{raw:""});
          prompt=request.prompt+"\n\nYour previous answer did not fit the required JSON Schema: "+response.result.error.message+". Answer again with only the corrected JSON.";
          continue;
        }
        const result=response.result.result;
        inputTokens+=result.inputTokens;
        outputTokens+=result.outputTokens;
        if(schema) {
          const kind=schema.type==="object" || schema.type==="array" ? schema.type : undefined;
          const json=Object.hasOwn(result,"json") ? {found:true,value:result.json} : extractJson(result.text,kind);
          const problem=json.found ? formatProblems(validateJson(json.value,schema)) : "the answer held no JSON";
          if(problem) {
            if(attempt===1) throw new OneShotError("BAD_JSON","The answer did not fit the JSON Schema after one retry",{raw:result.text.slice(0,65536)});
            prompt=request.prompt+"\n\nYour previous answer did not fit the required JSON Schema: "+problem+". Answer again with only the corrected JSON.";
            continue;
          }
          result.json=json.value;
        }
        this.reply({...response,result:{ok:true,result:{...result,inputTokens,outputTokens}}});
        return;
      }
    } catch(e) {
      this.reply({type:"response",id:frame.id,result:{ok:false,error:{code:oneShotCodeOf(e),message:e instanceof Error?e.message:String(e),...(e instanceof OneShotError && e.raw!==undefined && {raw:e.raw})}}});
    } finally {
      if(registered) this.calls.delete(p.callId);
      release?.();
    }
  }

  cancel(frame:Frame) {
    const p=frame.params?.[0];
    const entry=this.calls.get(p?.callId);
    if(entry && entry.owner===p.extensionId) {
      entry.controller.abort(new OneShotError("ABORTED","The extension cancelled the call"));
      if(entry.sent) {this.send(frame);return;}
      this.reply({type:"response",id:frame.id,result:{cancelled:true}});
    } else this.reply({type:"response",id:frame.id,result:{cancelled:false}});
  }
}

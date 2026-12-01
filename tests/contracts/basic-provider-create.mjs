import { mkdirSync } from "node:fs";
import { compare, finish } from "/contracts/basic-lib.mjs";

const path="/scratch/provider-create";
mkdirSync(path,{recursive:true});
await compare("register project","/api/projects","POST",{name:"provider-create",path},{normalize:r=>r.status});
const route="/api/project/provider-create/chat/sessions";
for(const request of [
  {providerId:"unregistered-fixture",title:"Test"},
  {providerId:"unregistered-fixture",designSlug:"preview"},
  {providerId:"unregistered-fixture",designSlug:"../invalid"},
  {providerId:"unregistered-fixture",assistant:true},
  {providerId:"mock",designSlug:"preview"},
  {providerId:"cursor"},
  {providerId:"antigravity"},
]){
  await compare("create "+JSON.stringify(request),route,"POST",request);
}
await compare("create internal mock session",route,"POST",{providerId:"mock",title:"Review"},{
  normalize:({status,body})=>({...body.data,status,id:typeof body.data?.id,createdAt:typeof body.data?.createdAt}),
});
finish("basic-provider-create");

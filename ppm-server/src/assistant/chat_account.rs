//! Account diagnosis is read-only. A change always requires the user's card.
use super::*;
const SWITCH_APPROVAL: &str = "Changing a chat's account changes which subscription pays for its work.";

pub(super) async fn status(ctx: &Ctx<'_>, args: &Value) -> Result<Value, Refusal> {
    let chat = resolve_chat(ctx, args).await.map_err(Refusal::Text)?;
    let id=chat.session_id.clone();
    let provider=chat.provider_id;
    if !matches!(provider,"claude"|"codex") { return text("This provider has no managed account switch."); } // provider-lint: allow(managed account bindings exist only for Claude and Codex; reject other providers explicitly)
    let mut out=api::db(ctx.s.clone(),move|db|crate::accounts::session_status::read(db,&id,provider)).await.map_err(|e|Refusal::Text(e.1))?;
    let live=ctx.s.chats.collab_status(&chat.project.name,&chat.session_id);
    for key in ["phase","waitingFor","accountStatus","queueCount"] { out[key]=live[key].clone(); }
    out["sessionId"]=json!(chat.session_id);
    out["providerId"]=json!(provider);
    Ok(out)
}

pub(super) async fn switch(ctx: &Ctx<'_>, args: &Value) -> Result<Value, Refusal> {
    let chat=resolve_chat(ctx,args).await.map_err(Refusal::Text)?;
    if !matches!(chat.provider_id,"claude"|"codex") { return text("This provider has no managed account switch."); } // provider-lint: allow(managed account switching supports only Claude and Codex; no inferred fallback)
    let target=args["accountId"].as_str().filter(|s|!s.is_empty()).ok_or_else(||Refusal::Text("accountId is required".into()))?.to_owned();
    let (id,provider,lookup)=(chat.session_id.clone(),chat.provider_id,target.clone());
    let (before,label)=api::db(ctx.s.clone(),move|db|{
        let a=crate::accounts::store::account(db,provider,&lookup)?.ok_or_else(||api::bad("Account not found"))?;
        Ok((crate::accounts::session_status::read(db,&id,provider)?["account"]["id"].clone(),crate::accounts::usage_caps::label_of(&a)))
    }).await.map_err(|e|Refusal::Text(e.1))?;
    ctx.approve_for("chat_switch_account",json!({"project":chat.project.name,"sessionId":chat.session_id,"accountId":target}),
        json!({"headline":format!("Use {label} for this chat's next message"),"facts":chat_card_facts(&chat.project.name,chat.facts.title.as_deref(),&chat.session_id,chat.provider_id),
        "warning":"Changes which subscription pays for the next turn. It does not stop or resend the current turn."}),
        json!({"sessionId":chat.session_id}),Some(SWITCH_APPROVAL.into())).await?;
    let current=status(ctx,args).await?;
    if current["account"]["id"]!=before { return text("Not switched: this chat's account changed while the card waited. Check its account again."); }
    let route=project_route(&chat.project.name,&session_subpath(&chat.session_id,"/account"),&[]);
    let result=(ctx.route)("PUT",route,Some(json!({"accountId":target,"expectedAccountId":before}))).await;
    if !result.ok { return text(result.error.unwrap_or_else(||"Could not switch account".into())); }
    Ok(json!({"sessionId":chat.session_id,"accountId":target,"applies":"next message"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_switch_still_asks_in_full_mode() {
        use crate::assistant::full_mode::{FullMode,FullModeAction,Verdict};
        let input=json!({"project":"demo","sessionId":"chat","accountId":"a"});
        let action=FullModeAction{tool:"chat_switch_account",input:&input,connection_id:None,touches_private:false,always_ask:Some(SWITCH_APPROVAL)};
        assert!(matches!(FullMode::default().verdict("assistant",true,Some(TurnOrigin::Ws),&action,&HashSet::new(),0),Verdict::Ask(_)));
    }
}

use super::*;
use std::{fs::Metadata, os::unix::fs::MetadataExt, time::SystemTime};
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/fs/browse", get(browse))
        .route("/api/fs/stat", get(stat))
        .route("/api/fs/list", get(list))
}
fn kind(m: &Metadata) -> &'static str {
    if m.is_dir() {
        "directory"
    } else if m.is_file() {
        "file"
    } else if m.is_symlink() {
        "symlink"
    } else {
        "unknown"
    }
}
fn time(t: std::io::Result<SystemTime>) -> String {
    let stamp = t
        .ok()
        .and_then(|t| jiff::Timestamp::try_from(t).ok())
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    format!("{stamp:.3}")
}
async fn stat(State(s): State<Server>, Query(q): Query<Params>) -> Response {
    let input = match query_path(&q) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    with_path(s,input,|root,path|{
        let (_dir,entry,m)=root.entry(&path.to_string_lossy())?;
        let name=path.file_name().map_or_else(||"/".into(),|n|n.to_string_lossy());
        let ctime=jiff::Timestamp::new(m.ctime(),m.ctime_nsec() as i32).map_err(|e|bad(e.to_string()))?;
        let mut row=json!({"path":path,"name":name,"kind":kind(&m),"size":m.len(),"mtime":time(m.modified()),"ctime":format!("{ctime:.3}"),"birthtime":time(m.created()),"mode":m.mode(),"readonly":m.mode() & 0o200==0,"isHidden":name.starts_with('.')});
        if m.is_symlink(){if let Ok(target)=std::fs::read_link(entry){row["target"]=json!(target);}}
        if m.is_dir(){if let Ok(dir)=root.directory(&path.to_string_lossy()){
            if let Ok(rd)=std::fs::read_dir(descriptor_path(&dir)){
                let count=rd.take(10000).count();row["childCount"]=count.into();if count==10000{row["truncated"]=true.into();}
            }
        }}
        Ok(api::ok(row).into_response())
    }).await.unwrap_or_else(failure)
}

async fn browse(State(s): State<Server>, Query(q): Query<Params>) -> Response {
    let show = q.get("showHidden").is_some_and(|v| v == "true");
    let input = q
        .get("path")
        .filter(|v| !v.is_empty())
        .cloned()
        .unwrap_or_else(|| "~".into());
    with_path(s,input,move|root,path|{
        let dir=root.directory(&path.to_string_lossy())?;
        let rd=std::fs::read_dir(descriptor_path(&dir)).map_err(|e|bad(e.to_string()))?;
        let mut entries=Vec::new();
        let mut truncated=false;
        for item in rd.flatten(){
            let name=item.file_name().to_string_lossy().into_owned();
            if !show && name.starts_with('.') {continue;}
            let child=path.join(&name);
            let Ok((_dir,_entry,m))=root.entry(&child.to_string_lossy()) else {continue};
            if entries.len()==5000{truncated=true;break;}
            let mut row=json!({"name":name,"path":child,"type":if m.is_dir(){"directory"}else{"file"},"kind":kind(&m),"modified":time(m.modified())});
            if m.is_file(){row["size"]=m.len().into();}
            entries.push(row);
        }
        let collator=icu_collator::Collator::try_new(Default::default(),Default::default()).map_err(|e|bad(e.to_string()))?;
        entries.sort_by(|a,b|{
            let file=|r:&Value|r["type"]=="file";
            file(a).cmp(&file(b)).then_with(||collator.compare(a["name"].as_str().unwrap(),b["name"].as_str().unwrap()))
        });
        let home=resolve("~")?;
        let mut breadcrumbs=Vec::new();
        for p in path.ancestors(){
            if p==home{breadcrumbs.push(json!({"name":"~","path":p}));break;}
            breadcrumbs.push(json!({"name":p.file_name().and_then(|n|n.to_str()).unwrap_or("/"),"path":p}));
        }
        breadcrumbs.reverse();
        let mut data=json!({"entries":entries,"current":path,"parent":path.parent(),"breadcrumbs":breadcrumbs,"sep":"/"});
        if truncated{data["truncated"]=true.into();}
        Ok(api::ok(data).into_response())
    }).await.unwrap_or_else(failure)
}

async fn list(State(s): State<Server>, Query(q): Query<Params>) -> Response {
    let Some(input) = q.get("dir").filter(|p| !p.is_empty()) else {
        return bad("dir is required").into_response();
    };
    let with_dirs = q.get("withDirs").is_some_and(|v| v == "1");
    with_path(s,input.clone(),move|root,path|{
        root.relative(&path.to_string_lossy())?;
        let mut files=Vec::new();
        let mut dirs=Vec::new();
        let mut level=vec![path.to_owned()];
        for depth in 0..=4{
            let mut next=Vec::new();
            for parent in level{
                let Ok(dir)=root.directory(&parent.to_string_lossy())else{continue};
                let Ok(rd)=std::fs::read_dir(descriptor_path(&dir))else{continue};
                for item in rd.flatten(){
                    let name=item.file_name();
                    if matches!(name.to_str(),Some(".git"|"node_modules"|".DS_Store")){continue;}
                    let child=parent.join(name);
                    let Ok((_dir,_path,m))=root.entry(&child.to_string_lossy())else{continue};
                    if m.is_file() && files.len()<200 {files.push(child);}
                    else if m.is_dir(){next.push(child);}
                }
                if files.len()==200{break;}
            }
            if depth==0{dirs.extend(next.iter().take(200).cloned());}
            level=next;
            if files.len()==200||level.is_empty(){break;}
        }
        let data=if with_dirs{json!({"dir":path,"dirs":dirs,"truncated":files.len()==200 || !level.is_empty(),"files":files})}else{json!(files)};
        Ok(api::ok(data).into_response())
    }).await.unwrap_or_else(failure)
}

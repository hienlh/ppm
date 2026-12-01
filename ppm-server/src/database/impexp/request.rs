use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug)]
pub(super) struct Preview<'a> {
    pub format: &'a str,
    pub delimiter: &'a str,
    pub header: bool,
    pub object: bool,
    pub key_field: &'a str,
    pub root_field: &'a str,
    pub columns: Vec<(&'a str, &'a str)>,
}

pub(super) fn section<'a>(obj: &'a Value, key: &str, label: &str) -> Result<&'a Value, String> {
    match obj.get(key) {
        None => Ok(&Value::Null),
        Some(v) if v.is_object() => Ok(v),
        _ => Err(format!("{label} must be an object")),
    }
}
fn choice<'a>(
    obj: &'a Value,
    key: &str,
    allowed: &[&str],
    default: &'a str,
    label: &str,
) -> Result<&'a str, String> {
    match obj.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_str()
            .filter(|s| allowed.contains(s))
            .ok_or_else(|| format!("{label} is not one of its choices")),
    }
}
pub(super) fn text<'a>(obj: &'a Value, key: &str, label: &str) -> Result<&'a str, String> {
    if obj[key].is_null() {
        return Ok("");
    }
    let s = obj[key]
        .as_str()
        .ok_or_else(|| format!("{label} must be text"))?;
    if s.encode_utf16().count() > 1024 {
        return Err(format!("{label} is longer than 1024 characters"));
    }
    Ok(s)
}

pub(super) fn columns<'a>(input: &'a Value, label: &str) -> Result<Vec<(&'a str, &'a str)>, String> {
    if input.is_null() {
        return Ok(vec![]);
    }
    let entries = input
        .as_array()
        .ok_or_else(|| format!("{label}: columns must be a list"))?;
    if entries.len() > 4096 {
        return Err(format!("{label}: at most 4096 columns can be mapped"));
    }
    let mut used = Vec::new();
    for e in entries {
        let (Some(src), Some(dst)) = (e["src"].as_str(), e["dst"].as_str()) else {
            return Err(format!(
                "{label}: every column needs a source and a target name"
            ));
        };
        if e.get("skip").is_some_and(|v| !v.is_boolean()) {
            return Err(format!(
                "{label}: every column needs a source and a target name"
            ));
        }
        if src.encode_utf16().count() > 1024 || dst.encode_utf16().count() > 1024 {
            return Err(format!(
                "{label}: a column name is longer than 1024 characters"
            ));
        }
        if e["skip"] != true {
            used.push((src, dst));
        }
    }
    if used.is_empty() && !entries.is_empty() {
        return Err(format!("{label}: no column is used"));
    }
    if used
        .iter()
        .any(|(s, d)| s.trim().is_empty() || d.trim().is_empty())
    {
        return Err(format!(
            "{label}: Source and target columns must be defined"
        ));
    }
    let mut names = HashSet::new();
    let mut duplicates = Vec::new();
    for &(_, dst) in &used {
        if !names.insert(dst) && !duplicates.contains(&dst) {
            duplicates.push(dst);
        }
    }
    if !duplicates.is_empty() {
        return Err(format!(
            "{label}: Target columns must be unique, duplicates found: {}",
            duplicates.join(", ")
        ));
    }
    Ok(used)
}

impl<'a> Preview<'a> {
    pub fn parse(body: &'a Value) -> Result<Self, String> {
        if !body.is_object() {
            return Err("Request body must be an object".into());
        }
        let format = body["format"]
            .as_str()
            .filter(|s| matches!(*s, "csv" | "json" | "jsonl"))
            .ok_or("format is not one Import reads")?;
        let options = section(body, "options", "options")?;
        let csv = section(options, "csv", "options.csv")?;
        let delimiter = choice(
            csv,
            "delimiter",
            &["", ",", ";", "\t", "|"],
            "",
            "Delimiter",
        )?;
        let header = csv
            .get("header")
            .map(|v| v.as_bool().ok_or("Has header row must be true or false"))
            .transpose()?
            .unwrap_or(true);
        let json = section(options, "json", "options.json")?;
        let object =
            choice(json, "style", &["array", "object"], "array", "JSON style")? == "object";
        Ok(Self {
            format,
            delimiter,
            header,
            object,
            key_field: text(json, "keyField", "Key field")?,
            root_field: text(json, "rootField", "Root field")?,
            columns: columns(&body["columns"], "Preview")?,
        })
    }
}

pub(super) fn export_options(body:&Value)->Result<crate::database::export_text::WriterOptions,String>{
    use crate::database::export_text::WriterOptions;
    let options=section(body,"options","options")?;
    let csv=section(options,"csv","options.csv")?;
    let xml=section(options,"xml","options.xml")?;
    fn pick(obj:&Value,key:&str,label:&str,allowed:&[&'static str])->Result<&'static str,String>{
        match obj.get(key){
            None=>Ok(allowed[0]),
            Some(v)=>allowed.iter().copied().find(|s|Some(*s)==v.as_str()).ok_or_else(||format!("{label} is not one of its choices"))
        }
    }
    fn flag(obj:&Value,key:&str,label:&str,default:bool)->Result<bool,String>{
        match obj.get(key){None=>Ok(default),Some(v)=>v.as_bool().ok_or_else(||format!("{label} must be true or false"))}
    }
    let mut o=WriterOptions::default();
    o.delimiter=pick(csv,"delimiter","Delimiter",&[",",";","\t","|"])?;
    o.quoted=flag(csv,"quoted","Quoted",false)?;
    o.header=flag(csv,"header","Has header row",true)?;
    o.bom=flag(csv,"bom","Write BOM",false)?;
    o.record=pick(csv,"recordDelimiter","Record Delimiter",&["\n","\r\n","\r"])?;
    o.booleans=match pick(csv,"booleanFormat","Boolean Format",&["true_false","true_false_upper","1_0"])?{"true_false_upper"=>("TRUE","FALSE"),"1_0"=>("1","0"),_=>("true","false")};
    let root=text(xml,"rootElement","Root element name")?;
    if !root.is_empty(){o.xml_root=root.into()}
    let item=text(xml,"itemElement","Item element name")?;
    if !item.is_empty(){o.xml_item=item.into()}
    let json=section(options,"json","options.json")?;
    o.object=pick(json,"style","JSON style",&["array","object"])?=="object";
    let key=text(json,"keyField","Key field")?;
    if !key.is_empty(){o.key=key.into()}
    o.root=text(json,"rootField","Root field")?.into();
    o.single_workbook=flag(options,"xlsxSingleFile","Create single file",false)?;
    Ok(o)
}

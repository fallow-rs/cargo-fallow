//! An offline map of resolved imports and file hotspots.

use std::path::Path;

use crate::console::Progress;
use crate::error::CliError;
use crate::hotspots::{self, HealthArgs};
use crate::render::output::Output;
use crate::structure::{config, source};
use crate::{runner, trace};

/// Score the workspace and connect each module to its direct dependencies.
pub fn run(
    manifest: Option<&Path>,
    flags: &[String],
    quiet: bool,
    output: &Output,
) -> Result<u8, CliError> {
    let progress = Progress::new(quiet);
    let workspace = runner::load(manifest, flags, progress)?;
    progress.step("Scoring the files");
    let settings = config::health_section(&workspace)?;
    let loaded = source::load(
        &workspace,
        source::Needs {
            functions: true,
            tokens: None,
        },
    );
    let scores = hotspots::file_scores(&loaded, &settings.exclude);
    drop(loaded);
    let (hotspots, summary) = hotspots::rank(
        workspace.root.as_std_path(),
        &HealthArgs::default(),
        &scores,
        None,
    )?;
    progress.step("Resolving the imports");
    let modules = trace::path::dependencies(&workspace);
    let data = serde_json::json!({"modules":modules,"hotspots":hotspots,"summary":summary});
    // A JSON string can contain an HTML end tag, even in a non-executable script.
    let safe = data
        .to_string()
        .replace('&', r"\u0026")
        .replace('<', r"\u003c")
        .replace('>', r"\u003e");
    output.primary(&PAGE.replacen("DATA", &safe, 1))?;
    Ok(0)
}

const PAGE: &str = r#"<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Workspace map | cargo fallow</title>
<style>
*{box-sizing:border-box}body{margin:4% auto;padding:0 3%;max-width:1260px;background:#f6f7fa;color:#19293d;font:15px/1.5 system-ui}
header{display:flex;align-items:center;gap:1em;flex-wrap:wrap}strong{color:#246651}h1{font-size:1.55rem;letter-spacing:-.04em;margin:0}
main,article{display:grid;grid-template-columns:1fr 2fr;gap:1rem;align-items:start}
article{grid-template-columns:1fr 1fr}section,aside{padding:1rem;border:1px solid #d5dce3;border-radius:12px;background:white;min-width:0}
h2{font-size:1rem;margin:0 0 .7rem}p,small{color:#526376}button,input{width:100%;border:0;border-radius:6px;padding:.65rem;background:transparent;color:inherit;text-align:left}
input{font:inherit;border:1px solid #becbd4;margin-bottom:.65rem}button{display:flex;gap:.6rem;align-items:baseline;cursor:pointer}
button:hover{background:#edf1f7}button[aria-current=true]{background:#d7efe5;color:#114735}
b{color:#a84411;min-width:3ch;text-align:right;font:600 .85rem monospace}code{overflow-wrap:anywhere}#list,article div{max-height:34rem;overflow:auto}
#focus{border-bottom:1px solid #d5dce3;padding-bottom:1em;margin-bottom:1em}#focus code{display:block;color:#12654e;font-size:1rem}#focus p{overflow-wrap:anywhere;margin:.3rem 0 0}
@media(max-width:750px){main,article{grid-template-columns:100%}#list{max-height:14rem}}
</style>
<header><strong>cargo fallow</strong><h1>Workspace map</h1></header>
<p id="stats"></p>
<main><aside><h2>Modules by hotspot score</h2><input id="filter" type="search" aria-label="Filter modules" placeholder="Find a module or file"><div id="list"></div></aside>
<section><div id="focus" aria-live="polite"></div><article><section><h2>Imported by</h2><div id="incoming"></div></section><section><h2>Imports</h2><div id="outgoing"></div></section></article></section></main>
<script type="application/json" id="data">DATA</script>
<script>
const el=id=>document.getElementById(id),{modules,hotspots,summary}=JSON.parse(el('data').textContent);
const scores=new Map(hotspots.map(h=>[h.path,h])),field=el('filter');
const text=(tag,s)=>{let n=document.createElement(tag);n.textContent=s;return n};
const counts=new Map();
for(const m of modules)counts.set(m.name,(counts.get(m.name)??0)+1);
modules.forEach((m,i)=>{
 if(counts.get(m.name)>1)m.name+=' · '+m.paths.join(', ');
 m.id=i;m.used=[];m.score=m.paths.reduce((v,p)=>Math.max(v,scores.get(p)?.score??-1), -1)
});
modules.forEach(m=>m.imports.forEach(i=>modules[i].used.push(m.id)));
const order=modules.map(m=>m.id).sort((a,b)=>modules[b].score-modules[a].score||modules[a].name.localeCompare(modules[b].name));
el('stats').textContent=modules.length+' modules · '+hotspots.length+' file hotspots · '+summary.since+' · Minimum commits: '+summary.min_commits+'. Select a module to follow its imports.';
let current=order[0];
function show(id,ids){
 const box=el(id);box.replaceChildren();
 if(!ids.length)box.append(text('small',id==='list'?'No matches':'None'));
 for(const i of ids){
  const m=modules[i],btn=document.createElement('button');
  btn.append(text('b',m.score<0?'·':m.score.toFixed(0)),text('code',m.name));
  btn.title=m.paths.join(', ');btn.setAttribute('aria-current',i===current);
  btn.addEventListener('click',()=>{current=i;if(id!=='list')field.value='';draw()});box.append(btn)
 }
}
function filter(){let q=field.value.toLowerCase();show('list',order.filter(i=>[modules[i].name,...modules[i].paths].some(s=>s.toLowerCase().includes(q))))}
function draw(){
 filter();let m=modules[current],focus=el('focus');if(!m)return;
 focus.replaceChildren(text('code',m.name));
 for(let p of m.paths){let h=scores.get(p);focus.append(text('p',p+(h?' · Score '+h.score+' · '+h.commits+' commits · '+h.trend:' · No hotspot')))}
 show('incoming',m.used);show('outgoing',m.imports)
}
field.addEventListener('input',filter);draw()
</script></html>"#;

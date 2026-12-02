//! Inline CSS and JavaScript of the documentation site (static strings).

pub const CSS: &str = r#"
:root{--bg:#ffffff;--fg:#1b1f24;--muted:#5b6570;--line:#d8dee4;--panel:#f6f8fa;--accent:#0b5fff;--code:#eef1f4;
--get:#0a7d3c;--post:#0b5fff;--put:#b25e00;--patch:#7a3fd1;--delete:#c4271c;--other:#5b6570}
@media (prefers-color-scheme:dark){:root:not([data-theme=light]){--bg:#0f1317;--fg:#e6eaee;--muted:#9aa5b1;--line:#2a323b;--panel:#161c22;--accent:#6aa0ff;--code:#1c242c;
--get:#4cc380;--post:#6aa0ff;--put:#f0a040;--patch:#b890f5;--delete:#ff7b72;--other:#9aa5b1}}
:root[data-theme=dark]{--bg:#0f1317;--fg:#e6eaee;--muted:#9aa5b1;--line:#2a323b;--panel:#161c22;--accent:#6aa0ff;--code:#1c242c;
--get:#4cc380;--post:#6aa0ff;--put:#f0a040;--patch:#b890f5;--delete:#ff7b72;--other:#9aa5b1}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.55 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}
header{position:sticky;top:0;z-index:5;display:flex;gap:12px;align-items:center;padding:10px 16px;background:var(--panel);border-bottom:1px solid var(--line)}
.brand{white-space:nowrap}.ver{color:var(--muted);font-size:13px}
#q{flex:1;min-width:120px;padding:7px 10px;border:1px solid var(--line);border-radius:6px;background:var(--bg);color:var(--fg);font:inherit}
#count{color:var(--muted);font-size:13px;min-width:70px}
.dl,button{font:inherit;color:var(--accent);background:none;border:1px solid var(--line);border-radius:6px;padding:5px 10px;cursor:pointer;text-decoration:none}
.layout{display:flex;align-items:flex-start}
nav{width:280px;flex:none;position:sticky;top:53px;max-height:calc(100vh - 53px);overflow:auto;padding:12px;border-right:1px solid var(--line)}
nav h3{font-size:12px;text-transform:uppercase;letter-spacing:.06em;color:var(--muted);margin:14px 0 4px}
.navop{display:block;padding:3px 6px;color:var(--fg);text-decoration:none;border-radius:4px;font-size:13px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.navop:hover{background:var(--code)}
main{flex:1;min-width:0;max-width:980px;padding:8px 24px 64px}
h1{font-size:28px}h2{margin-top:40px;border-bottom:1px solid var(--line);padding-bottom:6px}h3{margin:0 0 6px}h4{margin:18px 0 6px}
.op{border:1px solid var(--line);border-radius:8px;padding:14px 16px;margin:16px 0;background:var(--bg)}
.m{display:inline-block;min-width:56px;text-align:center;padding:1px 6px;border-radius:4px;font:600 12px ui-monospace,monospace;color:#fff;background:var(--other)}
.m-get{background:var(--get)}.m-post{background:var(--post)}.m-put{background:var(--put)}.m-patch{background:var(--patch)}.m-delete{background:var(--delete)}
.navop .m{min-width:44px;font-size:10px;color:#fff}
@media (prefers-color-scheme:dark){:root:not([data-theme=light]) .m{color:#0f1317}}
:root[data-theme=dark] .m{color:#0f1317}
code,pre{font:13px ui-monospace,SFMono-Regular,Menlo,Consolas,monospace}
code{background:var(--code);padding:1px 5px;border-radius:4px}
pre{background:var(--code);padding:10px 12px;border-radius:6px;overflow:auto;margin:6px 0}pre code{background:none;padding:0}
table{border-collapse:collapse;width:100%;margin:6px 0;font-size:14px}
th,td{border:1px solid var(--line);padding:5px 8px;text-align:left;vertical-align:top}th{background:var(--panel)}
.summary{font-weight:600;margin:4px 0}.meta,.mime{color:var(--muted);margin:4px 0}
.dep{color:var(--delete);font-size:12px;border:1px solid var(--delete);border-radius:4px;padding:0 4px}
.code{font:600 13px ui-monospace,monospace;padding:1px 6px;border-radius:4px;background:var(--code)}
.c2{color:var(--get)}.c4,.c5{color:var(--delete)}.c3{color:var(--put)}
.tabs .tab{margin-right:4px;padding:3px 10px;font-size:13px}.tabs .tab.on{background:var(--accent);color:var(--bg);border-color:var(--accent)}
.snip{display:none}.snip.on{display:block}
a{color:var(--accent)}
@media (max-width:760px){nav{display:none}main{padding:8px 16px}}
@media print{header,nav{display:none}.snip{display:block}}
"#;

pub const JS: &str = r#"
(function(){
var q=document.getElementById('q'),count=document.getElementById('count'),empty=document.getElementById('empty');
var ops=[].slice.call(document.querySelectorAll('.op')),navs=[].slice.call(document.querySelectorAll('.navop'));
function filter(){
  var t=q.value.trim().toLowerCase(),shown=0;
  ops.forEach(function(o){var hit=!t||(o.getAttribute('data-search')||'').indexOf(t)>=0;o.hidden=!hit;if(hit)shown++;});
  navs.forEach(function(n){n.hidden=!!t&&(n.getAttribute('data-search')||'').indexOf(t)<0;});
  [].forEach.call(document.querySelectorAll('section.tag'),function(s){
    s.hidden=!!t&&!s.querySelector('.op:not([hidden])');});
  document.getElementById('overview').hidden=!!t;
  count.textContent=t?shown+' match'+(shown===1?'':'es'):'';
  empty.hidden=!(t&&shown===0);
}
q.addEventListener('input',filter);
document.addEventListener('keydown',function(e){
  if(e.key==='/'&&document.activeElement!==q){e.preventDefault();q.focus();}
  else if(e.key==='Escape'&&document.activeElement===q){q.value='';filter();q.blur();}
});
document.addEventListener('click',function(e){
  var b=e.target;if(!b.classList||!b.classList.contains('tab'))return;
  var box=b.parentNode,i=b.getAttribute('data-tab');
  [].forEach.call(box.querySelectorAll('.tab'),function(x){x.classList.toggle('on',x===b);});
  [].forEach.call(box.querySelectorAll('.snip'),function(x){x.classList.toggle('on',x.getAttribute('data-pane')===i);});
});
var root=document.documentElement,th=document.getElementById('theme');
try{var s=localStorage.getItem('rigel-docs-theme');if(s)root.setAttribute('data-theme',s);}catch(e){}
th.addEventListener('click',function(){
  var dark=root.getAttribute('data-theme')==='dark'||(!root.getAttribute('data-theme')&&matchMedia('(prefers-color-scheme: dark)').matches);
  var next=dark?'light':'dark';root.setAttribute('data-theme',next);
  try{localStorage.setItem('rigel-docs-theme',next);}catch(e){}
});
})();
"#;

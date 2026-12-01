(function(){
var opened=false,started=false;
window.addEventListener("beforeprint",function(){opened=true;var b=document.getElementById("ppm-print-banner");if(b)b.remove();});
function banner(){
if(opened||document.getElementById("ppm-print-banner"))return;
var mac=/Mac|iPhone|iPad/.test(navigator.platform||navigator.userAgent);
var b=document.createElement("div");b.id="ppm-print-banner";b.setAttribute("role","alert");
var t=document.createElement("span");t.textContent="The print dialog did not open. Press "+(mac?"Cmd":"Ctrl")+"+P to save this as a PDF.";
var k=document.createElement("button");k.type="button";k.textContent="Print";k.onclick=function(){try{window.print();}catch(e){}};
b.appendChild(t);b.appendChild(k);(document.body||document.documentElement).appendChild(b);
}
function go(){
if(started)return;started=true;
setTimeout(function(){
try{window.print();}catch(e){}
setTimeout(banner,1000);
},300);
}
window.addEventListener("load",function(){
var f=document.fonts&&document.fonts.ready;
if(f)f.then(go,go);else go();
});
})();
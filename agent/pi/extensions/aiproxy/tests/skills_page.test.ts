import {readFileSync} from 'node:fs';
import {JSDOM} from 'jsdom';
import {expect,it} from 'vitest';
it('shows changed and removed files as text, keeps stale reviews, and confirms removal', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const file=(data:string)=>({data:btoa(data),executable:false});
 const snapshot={skills:{example:{enabled:true,published:{id:1,files:{'SKILL.md':file('old'),'gone.md':file('old')}},draft:{id:2,base_revision:1,note:'<img src=x>',files:{'SKILL.md':file('new')}}}}};
 let status=409; let attempts=0;
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.confirm=()=>false;w.TextDecoder=TextDecoder;w.fetch=(async (_input:unknown,init?:RequestInit)=>{if(init?.method==='POST'){attempts++;return Response.json({error:'write failed'},{status});}return Response.json(snapshot);}) as typeof w.fetch;}});
 const {document}=dom.window;
 const click=(selector:string)=>(document.querySelector(selector) as HTMLButtonElement).click();
 const settle=()=>new Promise(r=>setTimeout(r,0));
 await settle();
 expect(document.querySelector('input[type=password]')).toBeNull();
 expect(document.body.textContent).toContain('Skill hooks run only in Pi. Other MCP clients can still load the instructions.');
 click('[data-action=review]'); await settle();
 expect(document.body.textContent).toContain('Removed gone.md');
 expect(document.body.textContent).toContain('<img src=x>'); expect(document.querySelector('img')).toBeNull();
 click('[data-action=publish]'); await settle(); expect(document.querySelector('#status')?.textContent).toContain('409');
 status=500; click('[data-action=publish]'); await settle(); expect(document.querySelector('#status')?.textContent).toContain('500');
 click('[data-action=remove]'); expect(attempts).toBe(2);
 dom.window.close();
});

it('shows the issued draft token and clears it on revoke', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const calls:string[]=[];
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.fetch=(async (url:string,init?:RequestInit)=>{
  calls.push(init?.method+' '+url);
  if(init?.method==='POST') return Response.json({token:'test-secret',expires_in_seconds:900});
  if(init?.method==='DELETE') return Response.json({});
  return Response.json({skills:{}});
 }) as typeof w.fetch;}});
 const {document}=dom.window;
 const click=(id:string)=>(document.getElementById(id) as HTMLButtonElement).click();
 const settle=()=>new Promise(r=>setTimeout(r,0));
 await settle();
 click('generate-draft-token'); await settle();
 expect(document.body.textContent).toContain('test-secret');
 click('revoke-draft-token'); await settle();
 expect(document.body.textContent).not.toContain('test-secret');
 expect(calls).toContain('DELETE /api/skills/draft-token');
 dom.window.close();
});

it('discovers repository skills, selects a folder and imports the pinned revision with its note', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const calls:{url:string,body:unknown}[]=[];
 const commit='a'.repeat(40);
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.fetch=(async(url:string,init?:RequestInit)=>{
  if(init?.method==='POST') calls.push({url,body:JSON.parse(init.body as string)});
  if(url.endsWith('/discover')) return Response.json({commit,group:'my-repo',group_locked:false,skills:[
   {name:'example',description:'First skill',path:'skills/example'},
   {name:'example',description:'Alternate folder',path:'plugin/skills/example',pi_entries:['pi/extension.ts']},
  ]});
  return Response.json({skills:{}});
 }) as typeof w.fetch;}});
 try {
  const document=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0));
  await settle();
  expect(document.getElementById('hooks-reminder')?.textContent).toMatch(/local npm dependencies.*for Pi/i);
  const folder=document.getElementById('folder') as HTMLInputElement;
  folder.value='https://github.com/test/repo';
  (document.getElementById('find-skills') as HTMLButtonElement).click(); await settle();
  const picker=document.getElementById('skill-choice') as HTMLSelectElement;
  expect(picker.textContent).toContain('skills/example');
  expect(picker.textContent).toContain('plugin/skills/example');
  picker.value='1'; picker.dispatchEvent(new dom.window.Event('change'));
  expect(document.getElementById('skill-description')?.textContent).toBe('Alternate folder');
  const group=document.getElementById('import-group') as HTMLInputElement;
  expect([group.value,group.readOnly]).toEqual(['my-repo',false]);
  group.value='renamed';
  (document.getElementById('import-note') as HTMLTextAreaElement).value='Ask before installing tools';
  document.getElementById('import')!.dispatchEvent(new dom.window.Event('submit',{cancelable:true})); await settle();
  expect(calls).toEqual([
   {url:'/api/skills/discover',body:{url:'https://github.com/test/repo'}},
   {url:'/api/skills/import',body:{url:'https://github.com/test/repo',commit,group:'renamed',path:'plugin/skills/example',name:'example',server:false,note:'Ask before installing tools'}},
  ]);
 } finally {dom.window.close();}
});

it('skips skills that are already in the registry when selecting all', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const old={published:{id:1,files:{}}};
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.fetch=(async(path:string)=>Response.json(path.endsWith('/discover')
   ? {commit:'a'.repeat(40),group:'g',group_locked:true,skills:['old','new'].map(name=>({name,path:'skills/'+name}))}
   : {skills:{'g:old':old,'h:new':old}})) as typeof w.fetch;
 }});
 try {
  const doc=dom.window.document;
  const settle=()=>new Promise(r=>setTimeout(r,5));
  await settle();
  (doc.getElementById('folder') as HTMLInputElement).value='https://github.com/test/repo';
  doc.getElementById('find-skills')!.click(); await settle();
  doc.getElementById('select-all-skills')!.click();
  const boxes=[...doc.querySelectorAll<HTMLInputElement>('.group-choice')];
  expect(boxes.map(box=>[box.value,box.disabled,box.checked])).toEqual([['old',true,false],['new',false,true]]);
  expect((doc.getElementById('import-group') as HTMLInputElement).readOnly).toBe(true);
  expect(boxes[0]!.closest('label')!.textContent).toContain('already in registry');
 } finally {dom.window.close();}
});

it.each([false,true])('imports members with hooks only on explicit opt-in (%s)', async withHook => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const commit='a'.repeat(40), url='https://github.com/obra/superpowers';
 const names=['using-superpowers','brainstorming'];
 const calls:{url:string,body:unknown}[]=[];
 const source={owner:'obra',repo:'superpowers',commit};
 const entry='.pi/extensions/superpowers.ts', digest='b'.repeat(64);
 const skills=Object.fromEntries(names.map((name,i)=>[name,{draft:{
  id:i+1,base_revision:null,source:{...source,folder:'skills/'+name},files:{},
  ...(withHook && i===0 ? {pi_hook:{entry,sha256:digest}} : {}),
 }}]));
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.fetch=(async(path:string,init?:RequestInit)=>{
   if(init?.method==='POST') calls.push({url:path,body:JSON.parse(String(init.body))});
   if(path.endsWith('/discover')) return Response.json({commit,group:'superpowers',group_locked:false,skills:names.map(name=>({name,path:'skills/'+name,pi_entries:[entry]}))});
   return Response.json({skills:path.endsWith('/import-group') ? skills : {}});
  }) as typeof w.fetch;
 }});
 try {
  const doc=dom.window.document;
  const settle=()=>new Promise(r=>setTimeout(r,5));
  const click=(s:string)=>(doc.querySelector(s) as HTMLButtonElement).click();
  await settle();
  (doc.getElementById('folder') as HTMLInputElement).value=url;
  click('#find-skills'); await settle();
  click('#select-all-skills');
  if (withHook) doc.querySelector<HTMLSelectElement>('select[aria-label="Pi extension for using-superpowers"]')!.value=entry;
  doc.getElementById('import')!.dispatchEvent(new dom.window.Event('submit',{cancelable:true}));
  await settle();
  expect(calls[1]).toEqual({url:'/api/skills/import-group',body:{url,commit,group:'superpowers',note:null,skills:names.map((name,i)=>({
   name,path:'skills/'+name,...(withHook && i===0 ? {pi_entry:entry} : {}),
  }))}});
  expect(doc.querySelectorAll('.skill-group .skill-row')).toHaveLength(2);
  click('[data-action=review-group]'); await settle();
  click('[data-action=publish-group]'); await settle();
  if (withHook) {
   expect(calls).toHaveLength(2);
   const panel=doc.querySelector('[data-action=publish-group]')!.closest('details')!;
   expect(panel.querySelector('[role=alert]')?.textContent).toContain('using-superpowers');
   panel.querySelector('details')!.open=true;
   await settle();
   click('[data-action=publish-group]'); await settle();
  }
  expect(calls[2]).toEqual({url:'/api/skills/groups/obra/superpowers/actions',body:{actions:{
   'using-superpowers':{action:'publish',draft_revision:1,base_revision:null,...(withHook ? {hook_sha256:digest} : {})},
   'brainstorming':{action:'publish',draft_revision:2,base_revision:null},
  }}});
 } finally {dom.window.close();}
});

it('collapses group members and applies group controls without opening the list', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const source={owner:'obra',repo:'superpowers'};
 const skills={
  first:{enabled:true,published:{id:1,source,files:{}}},
  second:{enabled:false,published:{id:2,source,files:{}}},
  draft:{draft:{id:3,source,files:{}}},
 };
 const calls:unknown[]=[];
 let confirmDelete=false;
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.confirm=()=>confirmDelete;
  w.fetch=(async(path:string,init?:RequestInit)=>{
   if(init?.method==='POST') calls.push({path,body:JSON.parse(String(init.body))});
   return Response.json({skills});
  }) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0));
  const click=(a:string)=>d.querySelector<HTMLButtonElement>('[data-action='+a+']')!.click();
  await settle();
  const list=d.querySelector<HTMLDetailsElement>('.skill-group-members')!;
  expect(list.open).toBe(false);
  expect(list.querySelectorAll('.skill-row')).toHaveLength(3);
  click('enable-group'); await settle();
  click('disable-group'); await settle();
  click('remove-group');
  expect(calls).toHaveLength(2);
  confirmDelete=true;
  click('remove-group'); await settle();
  const path='/api/skills/groups/obra/superpowers/actions';
  expect(calls).toEqual([
   ...[true,false].map(enabled=>({path,body:{actions:{
    first:{action:'set_enabled',revision:1,enabled},second:{action:'set_enabled',revision:2,enabled},
   }}})),
   {path,body:{actions:{
    first:{action:'remove',revision:1,draft_revision:null},
    second:{action:'remove',revision:2,draft_revision:null},
    draft:{action:'remove',revision:null,draft_revision:3},
   }}},
  ]);
 } finally {dom.window.close();}
});

it('shows short names inside a named group and renames it', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const member=(repo:string)=>({enabled:true,published:{id:1,source:{owner:'o',repo},files:{}}});
 const skills={'gamedev:rpg':member('pack'),'gamedev:router':member('pack'),'solo:tool':member('solo'),mine:{enabled:true,published:{id:1,files:{}}}};
 const calls:unknown[]=[];
 let answer:string|null=null;
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.prompt=()=>answer;
  w.fetch=(async(path:string,init?:RequestInit)=>{
   if(init?.method==='POST') calls.push({path,body:JSON.parse(String(init.body))});
   return Response.json({skills});
  }) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0));
  await settle();
  expect(d.querySelector('.skill-group h2')!.textContent).toBe('gamedev');
  const names=[...d.querySelectorAll<HTMLElement>('.skill-name')];
  expect(names.map(n=>[n.textContent,n.title])).toEqual([['rpg','gamedev:rpg'],['router','gamedev:router'],['solo:tool','solo:tool'],['mine','mine']]);
  expect([...d.querySelectorAll('[data-action=group-listing] option')].map(o=>o.textContent)).toEqual(['All skills','Only rpg','Only router']);
  const buttons=()=>[...d.querySelectorAll<HTMLButtonElement>('[data-action=rename-group]')];
  expect(buttons()).toHaveLength(2);
  buttons()[0].click(); await settle();
  answer='gamedev'; buttons()[0].click(); await settle();
  expect(calls).toEqual([]);
  answer='games'; buttons()[0].click(); await settle();
  answer='tools'; buttons()[1].click(); await settle();
  expect(calls).toEqual([
   {path:'/api/skills/groups/o/pack/rename',body:{group:'games'}},
   {path:'/api/skills/groups/o/solo/rename',body:{group:'tools'}},
  ]);
 } finally {dom.window.close();}
});

it('chooses which skills of a group agents see', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const source={owner:'gamedev-skills',repo:'pack'};
 const member=(unlisted?:boolean)=>({enabled:true,published:{id:1,source,files:{}},...(unlisted?{unlisted}:{})});
 let skills:Record<string,unknown>={router:member(),rpg:member(),draft:{draft:{id:3,source,files:{}}}};
 const calls:{path:string,body:unknown}[]=[];
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.fetch=(async(path:string,init?:RequestInit)=>{
   if(init?.method==='POST') {
    calls.push({path,body:JSON.parse(String(init.body))});
    skills=calls.length===1 ? {router:member(),rpg:member(true)} : {router:member(true),rpg:member(true)};
   }
   return Response.json({skills});
  }) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0));
  const select=()=>d.querySelector<HTMLSelectElement>('[data-action=group-listing]')!;
  const shown=()=>select().selectedOptions[0].textContent;
  await settle();
  expect(shown()).toBe('All skills');
  expect([...select().options].map(o=>o.textContent)).toEqual(['All skills','Only router','Only rpg']);
  select().value='only:router'; select().dispatchEvent(new dom.window.Event('change')); await settle();
  expect(calls[0]).toEqual({path:'/api/skills/groups/gamedev-skills/pack/actions',body:{actions:{
   router:{action:'set_listed',revision:1,listed:true},rpg:{action:'set_listed',revision:1,listed:false},
  }}});
  expect(shown()).toBe('Only router');
  const rows=[...d.querySelectorAll('.skill-row')];
  expect(rows[0].textContent).not.toContain('Unlisted');
  expect(rows[1].textContent).toContain('Unlisted');
  rows[1].querySelector<HTMLButtonElement>('[data-action=set_listed]')!.click(); await settle();
  expect(calls[1]).toEqual({path:'/api/skills/rpg/actions',body:{action:'set_listed',revision:1,listed:true}});
  expect(shown()).toBe('Custom');
 } finally {dom.window.close();}
});

it('warns when Claude Code would not show every listed skill', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const skills=(count:number)=>Object.fromEntries(Array.from({length:count},(_,i)=>['s'+i,{enabled:true,published:{id:1,files:{}}}]));
 for (const [count,warns] of [[100,false],[101,true]] as const) {
  const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
   w.fetch=(async()=>Response.json({skills:skills(count)})) as unknown as typeof w.fetch;
  }});
  await new Promise(r=>setTimeout(r,0));
  expect(dom.window.document.body.textContent!.includes('101 skills are listed.')).toBe(warns);
  dom.window.close();
 }
});

it.each([true,false])('uses a supported server first (%s) or explains the instructions-only fallback', async available => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const commit='a'.repeat(40), url='https://github.com/test/repo';
 const server={name:'fixture',path:'skills/fixture',recipe:{package:'fixture-server',version:'1.2.3',integrity:'sha512-test',mcp:{bin:'fixture',args:['mcp']}}};
 const calls:unknown[]=[];
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.fetch=(async(path:string,init?:RequestInit)=>{
   if(path.endsWith('/discover')) return Response.json({commit,group:'repo',group_locked:false,skills:[{name:'fixture',path:'skills/fixture'}],
     ...(available?{server}:{server_warning:'Could not use server.json: unsupported transport'})});
   if(path.endsWith('/import')) calls.push(JSON.parse(String(init?.body)));
   return Response.json({skills:{}});
  }) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0)); await settle();
  (d.getElementById('folder') as HTMLInputElement).value=url;
  (d.getElementById('find-skills') as HTMLButtonElement).click(); await settle();
  const picker=d.getElementById('skill-choice') as HTMLSelectElement;
  expect(picker.disabled).toBe(available);
  if (available) expect(d.getElementById('server-preview')?.textContent).toContain('fixture-server');
  else {
   expect(d.getElementById('server-warning')?.textContent).toContain('unsupported transport');
   picker.value='0';
  }
  d.getElementById('import')!.dispatchEvent(new dom.window.Event('submit',{cancelable:true})); await settle();
  expect(calls).toEqual([{url,commit,group:'repo',path:'skills/fixture',name:'fixture',note:null,server:available}]);
 } finally {dom.window.close();}
});

it('moves one package editor to the clicked local card and hides edits on GitHub cards',async()=>{
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const snapshot={id:1,files:{}};
 const calls:{path:string,body:unknown}[]=[];
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.fetch=(async(path:string,init?:RequestInit)=>{
   if(init?.body) calls.push({path,body:JSON.parse(String(init.body))});
   return Response.json({skills:{one:{published:snapshot},two:{published:snapshot},upstream:{published:{...snapshot,source:{owner:'test'}}}}});
  }) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0)); await settle();
  const [one,two,upstream]=d.querySelectorAll('article');
  expect(upstream.querySelector('[data-action=edit]')).toBeNull();
  expect(upstream.querySelector('[data-action=edit-install]')).toBeNull();
  expect(upstream.querySelector('[data-action=check-update]')).not.toBeNull();
  const button=one.querySelector('[data-action=edit-install]') as HTMLButtonElement;
  expect(button.querySelector('path')?.getAttribute('d')).not.toBe(one.querySelector('[data-action=edit] path')?.getAttribute('d'));
  button.click();
  expect(one.querySelector('#install-panel')).not.toBeNull();
  (two.querySelector('[data-action=edit-install]') as HTMLButtonElement).click();
  expect(one.querySelector('#install-panel')).toBeNull();
  expect(two.querySelector('#install-panel')).not.toBeNull();
  d.getElementById('install-editor')!.dispatchEvent(new dom.window.Event('submit',{cancelable:true})); await settle();
  expect(calls[0]?.path).toBe('/api/skills/two/actions');
  expect(d.querySelectorAll('#install-panel')).toHaveLength(1);
 } finally {dom.window.close();}
});

it('labels an upstream update in the card header until approved or rejected', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const source={owner:'test'}, published={id:1,files:{},source};
 const draft={id:2,base_revision:1,files:{},source};
 const github={published};
 const skills={github,first:{draft},local:{published:{id:1,files:{}},draft:{...draft,source:null}}};
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.fetch=(async(path:string)=>{
   const skill=path.endsWith('/check-update')?{...github,draft}:github;
   return Response.json({skills:{...skills,github:skill}});
  }) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0)); await settle();
  const badge=()=>[...d.querySelectorAll('.skill-heading')].filter(row=>row.textContent?.includes('Update pending approval'));
  expect(badge()).toHaveLength(0);
  (d.querySelector('[data-action=check-update]') as HTMLButtonElement).click(); await settle();
  expect(badge()).toHaveLength(1);
  expect(badge()[0]?.querySelector('h2')?.textContent).toBe('github');
  (d.querySelector('article [data-action=reject]') as HTMLButtonElement).click(); await settle();
  expect(badge()).toHaveLength(0);
 } finally {dom.window.close();}
});

it('ignores discovery responses after the repository URL changes', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 let finish!:(value:Response)=>void; let imports=0;
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.fetch=(async(url:string)=>{
  if(url.endsWith('/discover')) return new Promise<Response>(resolve=>{finish=resolve;});
  if(url.endsWith('/import')) imports++;
  return Response.json({skills:{}});
 }) as typeof w.fetch;}});
 try {
  const {document}=dom.window, settle=()=>new Promise(r=>setTimeout(r,0)); await settle();
  const folder=document.getElementById('folder') as HTMLInputElement;
  folder.value='https://github.com/test/old';
  (document.getElementById('find-skills') as HTMLButtonElement).click();
  folder.value='https://github.com/test/new'; folder.dispatchEvent(new dom.window.Event('input'));
  finish(Response.json({commit:'a'.repeat(40),skills:[{name:'old',description:'Old',path:'skill'}]})); await settle();
  expect((document.getElementById('import-selection') as HTMLElement).hidden).toBe(true);
  document.getElementById('import')!.dispatchEvent(new dom.window.Event('submit',{cancelable:true})); await settle();
  expect(imports).toBe(0);
 } finally {dom.window.close();}
});

it('starts with a compact skill list, labelled icon actions and collapsed forms', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const snapshot={id:1,note:'Keep this note',metadata:{description:'Migrate applications to Rust'},files:{'SKILL.md':{data:btoa('skill body'),executable:false},'whole-app.md':{data:btoa('companion'),executable:false}}};
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.TextDecoder=TextDecoder;w.fetch=(async()=>Response.json({skills:{'rust-anything':{enabled:true,published:snapshot}}})) as typeof w.fetch;}});
 try {
  const {document}=dom.window;
  await new Promise(r=>setTimeout(r,0));
  const row=document.querySelector('#skills article')!;
  expect(row.querySelector('.skill-heading')?.textContent).toContain('rust-anything');
  expect(row.querySelector('.skill-description')?.textContent).toBe('Migrate applications to Rust');
  for(const button of row.querySelectorAll('button')) {
   expect(button.title).not.toBe('');
   expect(button.getAttribute('aria-label')).toBe(button.title);
   expect(button.querySelector('svg')).not.toBeNull();
  }
  const editor=document.querySelector('#editor-panel') as HTMLDetailsElement;
  const importer=document.querySelector('#import-panel') as HTMLDetailsElement;
  expect(editor.open).toBe(false); expect(importer.open).toBe(false);
  const list=document.getElementById('skills')!;
  const access=document.querySelector('.agent-access')!;
  for (const control of [editor,importer,access]) {
   expect(control.parentElement).toBe(list.parentElement);
   expect(control.compareDocumentPosition(list) & dom.window.Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  }
  expect(editor.querySelector('summary')?.textContent).toBe('New skill');
  expect(importer.querySelector('summary')?.textContent).toBe('Import skill');
  expect(document.querySelector('#ref')).toBeNull();
  expect(document.querySelector('label[for="folder"]')?.textContent).toBe('Repository URL');
  (row.querySelector('[data-action=edit]') as HTMLButtonElement).click();
  expect(editor.open).toBe(true);
  expect(editor.closest('article')).toBe(row);
  expect((document.querySelector('#note') as HTMLTextAreaElement).value).toBe('Keep this note');
  expect((document.querySelector('#content') as HTMLTextAreaElement).value).toBe('skill body');
  (document.getElementById('new') as HTMLButtonElement).click();
  expect(editor.closest('article')).toBeNull();
  expect(editor.compareDocumentPosition(list) & dom.window.Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
 } finally {dom.window.close();}
});

it('links to the pinned GitHub skill and views the published revision inside its card',async()=>{
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const file=(value:string)=>({data:btoa(value),executable:false});
 const source={owner:'owner',repo:'repo',folder:'skills/example',commit:'a'.repeat(40)};
 const published={id:3,source,note:'published note',files:{'skills/example/SKILL.md':file('<img src=x>'),'reference.md':file('published reference')},
  pi_hook:{entry:'pi/start.ts',skill_path:'skills/example/SKILL.md',sha256:'hook-digest'},
  install:{recipe:{package:'fixture'},sha256:'9706e78973ab3cf7efe5a3fd78fd2bd13bb19af9e49996ca62c1d1fe64153278'}};
 const draft={id:4,base_revision:3,source:{...source,commit:'b'.repeat(40)},files:{'SKILL.md':file('draft only')}};
 const skills={imported:{published,draft},local:{published:{id:1,files:{}}},newImport:{draft:{...draft,source:{...source,folder:'.'}}}};
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.TextDecoder=TextDecoder; w.fetch=(async()=>Response.json({skills})) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document; await new Promise(r=>setTimeout(r,0));
  const row=(name:string)=>[...d.querySelectorAll('article')].find(article=>article.querySelector('h2')?.textContent===name)!;
  const [card,local,newImport]=['imported','local','newImport'].map(row);
  const link=card.querySelector<HTMLAnchorElement>('a[data-action=source]');
  expect(link?.href).toBe('https://github.com/owner/repo/tree/'+source.commit+'/skills/example');
  expect(link?.getAttribute('aria-label')).toBe('View on GitHub');
  expect(link?.querySelector('svg')).toBeTruthy();
  expect(local.querySelector('[data-action=source]')).toBeNull();
  expect(newImport.querySelector<HTMLAnchorElement>('[data-action=source]')?.href).toBe('https://github.com/owner/repo/tree/'+source.commit);
  expect(newImport.querySelector('[data-action=view]')).toBeNull();
  card.querySelector<HTMLButtonElement>('[data-action=view]')!.click(); await new Promise(r=>setTimeout(r,0));
  const panel=card.querySelector<HTMLDetailsElement>('.skill-current')!;
  expect(panel.open).toBe(true);
  expect(panel.querySelector('summary')?.textContent).toContain('revision 3');
  for(const value of ['<img src=x>','published note','published reference','fixture','pi/start.ts','hook-digest']) expect(panel.textContent).toContain(value);
  expect([...panel.querySelectorAll('strong')].map(node=>node.textContent)).toContain('Pi install recipe');
  expect([...panel.querySelectorAll('pre')].map(node=>node.textContent)).toContain(published.install.sha256);
  expect(panel.querySelector('img')).toBeNull();
  expect(panel.textContent).not.toContain('draft only');
 } finally {dom.window.close();}
});

it('keeps draft review collapsed until requested and requires review before publishing', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 let writes=0;
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.TextDecoder=TextDecoder;w.fetch=(async(_url:unknown,init?:RequestInit)=>{if(init?.method==='POST') writes++;return Response.json({skills:{example:{enabled:false,draft:{id:2,base_revision:null,metadata:{description:'Example'},files:{'SKILL.md':{data:btoa('body'),executable:false}}}}}});}) as typeof w.fetch;}});
 try {
  const {document}=dom.window;
  await new Promise(r=>setTimeout(r,0));
  const review=document.querySelector('.skill-review') as HTMLDetailsElement;
  expect(review.open).toBe(false);
  expect(document.querySelector('[data-action=publish]')?.closest('.skill-review')).toBe(review);
  (document.querySelector('[data-action=review]') as HTMLButtonElement).click();
  expect(review.open).toBe(true);
  expect(writes).toBe(0);
 } finally {dom.window.close();}
});


it('builds each draft comparison only on first open', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const snapshot={skills:{example:{enabled:true,published:{id:1,files:{'SKILL.md':{data:btoa('PUBLISHED-CANARY'),executable:false}}},draft:{id:2,base_revision:1,files:{'SKILL.md':{data:btoa('DRAFT-CANARY'),executable:false}}}}}};
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.TextDecoder=TextDecoder;w.fetch=(async()=>Response.json(snapshot)) as typeof w.fetch;}});
 try {
  const settle=()=>new Promise(r=>setTimeout(r,0));
  await settle();
  const {document}=dom.window;
  const panel=document.querySelector('.skill-review') as HTMLDetailsElement;
  expect(panel.open).toBe(false);
  expect(panel.querySelector('pre')).toBeNull();
  expect(panel.textContent).not.toContain('DRAFT-CANARY');
  (document.querySelector('[data-action=review]') as HTMLButtonElement).click();
  await settle();
  expect(panel.textContent).toContain('PUBLISHED-CANARY');
  expect(panel.textContent).toContain('DRAFT-CANARY');
  const count=panel.querySelectorAll('pre').length;
  panel.open=false; await settle();
  panel.open=true; await settle();
  expect(panel.querySelectorAll('pre')).toHaveLength(count);
 } finally {dom.window.close();}
});

it('imports the discovered Pi entry and requires exact code approval', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const digest='b'.repeat(64), commit='a'.repeat(40);
 const calls:{url:string,body:any}[]=[];
 const snapshot={skills:{example:{enabled:false,draft:{id:2,base_revision:null,pi_hook:{entry:'pi/start.ts',skill_path:'skills/example/SKILL.md',sha256:digest},files:{'skills/example/SKILL.md':{data:btoa('skill text')},'pi/start.ts':{data:btoa('export default () => {}')}}}}}};
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){
  w.TextDecoder=TextDecoder;
  w.fetch=(async(url:string,init?:RequestInit)=>{
   if(init?.method==='POST') calls.push({url,body:JSON.parse(init.body as string)});
   if(url.endsWith('/discover')) return Response.json({commit,skills:[{name:'example',description:'Example',path:'skills/example',pi_entries:['pi/start.ts']}]});
   return Response.json(url.endsWith('/import')?snapshot:{skills:{}});
  }) as typeof w.fetch;
 }});
 try {
  const d=dom.window.document, settle=()=>new Promise(r=>setTimeout(r,0));
  await settle();
  (d.getElementById('folder') as HTMLInputElement).value='https://github.com/test/repo';
  (d.getElementById('find-skills') as HTMLButtonElement).click(); await settle();
  const choice=d.getElementById('skill-choice') as HTMLSelectElement;
  choice.value='0'; choice.dispatchEvent(new dom.window.Event('change'));
  const extension=d.getElementById('pi-entry') as HTMLSelectElement;
  expect(extension.value).toBe('');
  extension.value='pi/start.ts';
  d.getElementById('import')!.dispatchEvent(new dom.window.Event('submit',{cancelable:true}));
  await settle();
  expect(calls.at(-1)?.body.pi_entry).toBe('pi/start.ts');
  expect(d.querySelector('.skill-heading')?.textContent).toContain('Pi hooks · pending approval');
  const publish=d.querySelector('[data-action=publish]') as HTMLButtonElement;
  expect(publish.title).toBe('Approve code & publish');
  publish.click(); expect(calls).toHaveLength(2);
  (d.querySelector('[data-action=review]') as HTMLButtonElement).click(); await settle();
  expect(d.querySelector('.skill-review')?.textContent).toContain(digest);
  publish.click(); await settle();
  expect(calls.at(-1)?.body).toEqual({action:'publish',base_revision:null,draft_revision:2,hook_sha256:digest});
 } finally {dom.window.close();}
});

it('reviews the complete Pi install recipe and sends the exact digest', async () => {
 const page=readFileSync(new URL('../../../../../src/skills_page.html',import.meta.url),'utf8');
 const recipe={package:'fixture',version:'1.2.3',integrity:'sha512-fixture',mcp:{bin:'test-mcp',args:['--stdio']}};
 const snapshot={skills:{example:{draft:{id:2,base_revision:null,files:{},install:{recipe,sha256:'digest'}}}}};
 const posts:unknown[]=[];
 const dom=new JSDOM(page,{url:'https://proxy.test/skills',runScripts:'dangerously',beforeParse(w){w.fetch=(async (_:unknown,init?:RequestInit)=>{
  if(init?.body) posts.push(JSON.parse(String(init.body)));
  return Response.json(snapshot);
 }) as typeof w.fetch;}});
 try {
  const click=(s:string)=>(dom.window.document.querySelector(s) as HTMLButtonElement).click();
  const settle=()=>new Promise(r=>setTimeout(r,5));
  await settle();
  click('[data-action=review]'); await settle();
  expect(dom.window.document.body.textContent).toContain('--stdio');
  click('[data-action=publish]'); await settle();
  expect(posts).toEqual([{action:'publish',base_revision:null,draft_revision:2,install_sha256:'digest'}]);
 } finally {dom.window.close();}
});

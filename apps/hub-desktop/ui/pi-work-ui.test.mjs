import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {pathToFileURL} from 'node:url';
const root=process.env.HUB_AI_UI_ROOT?pathToFileURL(process.env.HUB_AI_UI_ROOT.replace(/[\\/]+$/,'')+'/'):new URL('.',import.meta.url);
const {JSDOM}=createRequire(new URL('../../../package.json',import.meta.url))('jsdom');
const work=await import(new URL('pi-work.mjs',root));
const drafts=await import(new URL('pi-work-drafts.mjs',root));
const planMod=await import(new URL('pi-work-plan.mjs',root));
const summaryMod=await import(new URL('pi-changes-summary.mjs',root));
const aiDraftMod=await import(new URL('pi-work-ai-drafts.mjs',root));
const {renderPiApproval}=await import(new URL('pi-approval.mjs',root));
const {createDesktopControlMetrics}=await import(new URL('desktop-control-metrics.mjs',root));
const {initShellControl}=await import(new URL('shell-control.mjs',root));
const {createPiModelPicker}=await import(new URL('pi-model-picker.mjs',root));
const {createPiPermissionPresets}=await import(new URL('pi-permission-presets.mjs',root));
const {createConnectionChat,createConnectionModels,parseRef}=await import(new URL('byok-chat.mjs',root));
const connectionPicker=await import(new URL('pi-work-connection.mjs',root));
const engineChoice=await import(new URL('pi-work-engine.mjs',root));
const connectionState=await import(new URL('ai-connection-state.mjs',root));
const {createPiChanges}=await import(new URL('pi-changes.mjs',root));
const market=await import(new URL('ai-market.mjs',root));
const harness=await import(new URL('harness-market.mjs',root));
const piInterrupted=await import(new URL('pi-work-interrupted.mjs',root));
const goal=await import(new URL('pi-goal.mjs',root));
const piRail=await import(new URL('pi-rail.mjs',root));
const piPages=await import(new URL('pi-pages.mjs',root));
const piView=await import(new URL('pi-work-view.mjs',root));
const helperUrl=process.env.HUB_AI_HISTORY_FILE?pathToFileURL(process.env.HUB_AI_HISTORY_FILE):new URL('./pi-work-history.mjs',root);
const {renderPiWorkHistory}=await import(helperUrl);
const app=readFileSync(process.env.HUB_AI_APP_FILE??new URL('./app.js',root),'utf8');
const start=app.indexOf('function initPiWork('),end=app.indexOf('\nif (!startupTool) window.addEventListener("beforeunload"',start);
assert.ok(start>=0&&end>start);
const initialize=new Function('deps',`
  const {document,invoke,history,Node,Event,navigator,ResizeObserver,controlMetrics,renderPiWorkHistory,renderPiApproval,createPiModelPicker,createPiChanges,createPiWorkController,createPiWorkDrafts,piWorkDraftLength,hubWorkHistoryEntries,pendingActionsOf,toolCallsOf,piWorkIsTerminal,piWorkStatusLabel,piWorkErrorText}=deps;
  const {createPiPermissionPresets,createConnectionChat,createConnectionModels,parseRef}=deps;
  const {CONNECTION_NOTE,connectionChoices,renderConnectionPicker,syncConnectionModel}=deps;
  const {codexChoice,claudeChoice,renderEnginePicker}=deps;
  const {aiConnectionState,sendBlockReason}=deps;
  let refreshPiWorkConnection=()=>{};
  const {createMarketController,normalizeListings,showDisclosure,piInterrupted,piView}=deps;
  const {canRaiseCap,createCapPanel,createDoubtPanel,spendText}=deps;
  const {GOAL_CONTINUE_PROMPT,GOAL_MAX_ROUNDS,buildGoalPrompt,createGoalStore,goalTextOf,nextGoalAction,parseGoalSteps}=deps;
  const {createMemoryStore,renderPiRail,withMemory,withoutMemory,piPages}=deps;
  const {createPlanStore,planProgress,renderPlan,createChangeSummary,PI_WORK_MAX_PROMPT_CHARS,createAiDraftStore,renderDraftCards}=deps;
  const openAiDraft=()=>{};
  const safeStorage=null;
  const railNav={visit(){},handle(){}};
  const WHEN=new Intl.DateTimeFormat('ja-JP');
  let savedWorkspace=deps.workspace,currentView='ai',startupTool=null,refreshPiWorkComposer=()=>{},refreshHubWorkHistory=()=>{},piWorkDraftHandler=null,syncPiChangesView=null;
  const dev={path:document.querySelector('#workspace-path')};
  const requestAnimationFrame=fn=>fn(),updatePiWorkEmptyState=()=>{},autoscroll=()=>{},rightRailAvailable=()=>false,navigateFrom=()=>{},openHubPath=()=>{},enterBrowser=()=>{};
  async function refreshWorkspace(){savedWorkspace=await invoke('dev_workspace');refreshPiWorkComposer();}
  ${app.slice(start,end)}
  const controller=initPiWork(deps.piWorkOptions);
  return {controller,handoff: draft=>piWorkDraftHandler(draft),workspace:()=>savedWorkspace,view: value=>{currentView=value;syncPiChangesView?.(value);}};
`);
const run=(overrides={})=>({id:'r1',workspace:'C:/work/project',prompt:'依頼1',model:'ollama/model',status:'done',startedAtMs:1,continuation:{available:true},pendingActions:[],toolCalls:[],...overrides});
const flush=()=>new Promise(resolve=>setImmediate(resolve));
async function fixture(t,{runs=[run()],workspace='C:/work/project',cli=[],diff=null,workOptions=null,interrupted=null,codex=null,claude=null,catalog={models:[]}}={}){
  const dom=new JSDOM(readFileSync(process.env.HUB_AI_HTML_FILE??new URL('index.html',root),'utf8'),{url:'http://fixture.invalid/'}),document=dom.window.document,calls=[];
  dom.window.HTMLElement.prototype.scrollTo=function({top=0}={}){this.scrollTop=top;};dom.window.HTMLElement.prototype.scrollIntoView=function(){};
  document.querySelector('#ai-more').showModal=function(){this.open=true;};
  let selectedWorkspace=workspace,pick=null,startError=null,modelCatalog=catalog,startIds=[];
  const invoke=async(command,args)=>{calls.push([command,args]);if(command==='pi_work_codex_engine'&&codex)return codex;if(command==='pi_work_claude_engine'&&claude)return claude;if(command==='pi_work_diff'&&diff)return diff(args);if(command==='pi_work_list')return runs;if(command==='pi_work_interrupted'&&interrupted)return interrupted;if(command==='pi_work_interrupted_dismiss')return;if(command==='pi_work_models')return modelCatalog;if(command==='dev_workspace')return selectedWorkspace;if(command==='set_dev_workspace'){selectedWorkspace=args.path;return;}if(command==='pick_dev_workspace'){if(pick)selectedWorkspace=pick;return pick;}if(command==='pi_work_start'){if(startError)throw startError;return run({id:startIds.shift()??'started',workspace:selectedWorkspace,status:'running',prompt:args.prompt,continuation:{available:false}});}if(command==='pi_work_decide'||command==='pi_work_cancel')return run({id:args.runId??args.id,status:'running'});throw Error('unexpected '+command);};
  const timers={setInterval:()=>1,clearInterval:()=>{}};
  const api=initialize({piInterrupted,piView,...goal,...piRail,piPages,...work,...drafts,...planMod,...summaryMod,...aiDraftMod,...connectionPicker,...engineChoice,...connectionState,...market,...harness,createPiPermissionPresets,createConnectionChat,createConnectionModels,parseRef,document,invoke,piWorkOptions:workOptions?.(invoke),history:cli,workspace,Node:dom.window.Node,Event:dom.window.Event,navigator:dom.window.navigator,ResizeObserver:class{observe(){}},controlMetrics:createDesktopControlMetrics({now:()=>0}),renderPiWorkHistory,renderPiApproval,createPiModelPicker,createPiChanges,createPiWorkController:options=>work.createPiWorkController({...options,timers})});
  t.after(()=>{api.controller.dispose();dom.window.close();});await flush();
  const el=id=>document.querySelector('#'+id),select=id=>{document.querySelector(`.piw-history-item[data-kind="hub"][data-run-id="${id}"]`).click();};
  return {...api,dom,document,calls,el,select,pick:value=>{pick=value;},failStart:value=>{startError=value;},startIds:value=>{startIds=[...value];},models:value=>{modelCatalog=value;}};
}

test('model picker integration loads initially and an explicit refresh preserves typed models while discovering new candidates',async t=>{
  const f=await fixture(t,{runs:[]});
  assert.deepEqual(f.calls.filter(([command])=>command==='pi_work_models'),[['pi_work_models',{refresh:false}]]);
  f.el('pi-work-model').value='my-provider/typed-model';
  f.models({models:['provider/new-model'],ready:['provider/new-model'],default:'provider/new-model',locations:{'provider/new-model':'api'}});
  f.el('pi-work-model-refresh').click();await flush();
  assert.deepEqual(f.calls.filter(([command])=>command==='pi_work_models'),[['pi_work_models',{refresh:false}],['pi_work_models',{refresh:true}]]);
  assert.equal(f.el('pi-work-model').value,'my-provider/typed-model');
  assert.deepEqual([...f.el('pi-work-model-list').options].map(option=>option.value),['provider/new-model','my-provider/typed-model']);
  assert.match(f.el('pi-work-model-status').textContent,/利用可能 1件/);assert.match(f.el('pi-work-model-list').options[0].label,/API/);
});

test('history inspection and repeated polling keep model, grants and verification untouched and captured start/Enter cannot launch',async t=>{
  const f=await fixture(t);f.el('pi-work-model').value='my-model';for(const id of ['allow-write','allow-exec','allow-http'])f.el('pi-work-'+id).checked=true;f.el('pi-work-verify-program').value='node';f.el('pi-work-verify-args').value='verify.mjs';f.el('pi-work-prompt').value='new draft';
  const captured=f.el('pi-work-start').onclick;f.select('r1');await f.controller.poll();
  assert.equal(f.el('pi-work-model').value,'my-model');for(const id of ['allow-write','allow-exec','allow-http'])assert.equal(f.el('pi-work-'+id).checked,true);assert.equal(f.el('pi-work-verify-program').value,'node');assert.equal(f.el('pi-work-verify-args').value,'verify.mjs');
  assert.equal(f.el('pi-work-finished').hidden,false);assert.equal(f.document.querySelector('.piw-composer').hidden,true);assert.equal(f.el('pi-work-start').disabled,true);assert.equal(f.el('pi-work-resume').hidden,true);
  f.el('pi-work-prompt').value='saved run draft';f.el('pi-work-start').disabled=false;captured();f.el('pi-work-prompt').dispatchEvent(new f.dom.window.KeyboardEvent('keydown',{key:'Enter',bubbles:true}));await flush();assert.equal(f.calls.filter(([command])=>command==='pi_work_start').length,0);
  f.el('pi-work-new').click();assert.equal(f.el('pi-work-prompt').value,'new draft');f.select('r1');assert.equal(f.el('pi-work-prompt').value,'saved run draft');
});

test('explicit Continue resets permissions and verification and sends the exact original conversation only after workspace match',async t=>{
  const f=await fixture(t,{workspace:'C:/other'});f.el('pi-work-model').value='previous-model';for(const id of ['allow-write','allow-exec','allow-http'])f.el('pi-work-'+id).checked=true;f.el('pi-work-verify-program').value='node';f.select('r1');f.el('pi-work-finished-action').click();
  assert.equal(f.el('pi-work-model').value,'ollama/model');for(const id of ['allow-write','allow-exec','allow-http'])assert.equal(f.el('pi-work-'+id).checked,false);assert.equal(f.el('pi-work-verify-program').value,'');assert.equal(f.el('pi-work-resume').hidden,false);assert.equal(f.document.querySelector('.piw-composer').hidden,false);
  f.el('pi-work-prompt').value='続き';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input'));assert.equal(f.el('pi-work-start').disabled,true);
  await f.el('pi-work-resume-workspace').onclick();assert.equal(f.workspace(),'C:/work/project');assert.equal(f.el('pi-work-start').disabled,false);f.el('pi-work-start').click();await flush();
  const request=f.calls.find(([command])=>command==='pi_work_start')[1];assert.equal(request.resumeRunId,'r1');assert.equal(request.engine,'thin');assert.equal(request.workspace,'C:/work/project');assert.equal(request.prompt,'続き');assert.equal(request.allowWrite,false);assert.equal(request.allowExec,false);assert.equal(request.allowHttp,false);assert.equal(Object.hasOwn(request,'verification'),false);
});


test('a saved standard run is view-only: retired note, new-run button, no resume, and the new run is thin',async t=>{
  const f=await fixture(t,{runs:[run({engine:'pi',prompt:'旧方式の依頼',continuation:{available:false,error:'standard_engine_retired'}})]});
  f.select('r1');
  assert.equal(f.el('pi-work-finished').hidden,false);assert.equal(f.el('pi-work-finished-text').textContent,'この作業は旧方式のため再開できません');assert.equal(f.el('pi-work-finished-action').textContent,'この依頼で新しく始める');
  f.el('pi-work-finished-action').click();
  assert.equal(f.el('pi-work-resume').hidden,true);assert.equal(f.el('pi-work-prompt').value,'旧方式の依頼');assert.equal(f.document.querySelector('.piw-composer').hidden,false);
  f.el('pi-work-start').click();await flush();
  const request=f.calls.find(([command])=>command==='pi_work_start')[1];assert.equal(request.engine,'thin');assert.equal(Object.hasOwn(request,'resumeRunId'),false);assert.equal(request.prompt,'旧方式の依頼');
  assert.equal(f.document.querySelector('#pi-work-engine'),null);
});
test('browser handoff while inspecting terminal history creates a new draft and explicit Continue preserves same-run append',async t=>{
  const f=await fixture(t);f.el('pi-work-model').value='unchanged';f.el('pi-work-prompt').value='new note';f.select('r1');f.el('pi-work-prompt').value='run note';f.handoff('browser note');assert.equal(f.el('pi-work-title').textContent,'新しい作業');assert.equal(f.el('pi-work-prompt').value,'new note\n\nbrowser note');assert.equal(f.el('pi-work-model').value,'unchanged');assert.equal(f.el('pi-work-resume').hidden,true);
  f.select('r1');assert.equal(f.el('pi-work-prompt').value,'run note');f.el('pi-work-finished-action').click();f.handoff('continued page');assert.equal(f.el('pi-work-prompt').value,'run note\n\ncontinued page');assert.equal(f.el('pi-work-resume').hidden,false);assert.equal(f.calls.filter(([command])=>command==='pi_work_start').length,0);
});

test('project history delegates exact hub/CLI identities, full paths, search, groups and live busy guards',async t=>{
  const cli={id:'r1',workspace:'C:/other/project',prompt:'CLI task',agent:'codex',status:'done',startedAtMs:2},f=await fixture(t,{cli:[cli]});let opened=0;const card=f.document.createElement('article'),button=f.document.createElement('button'),details=f.document.createElement('div');details.className='history-details';details.hidden=true;button.onclick=()=>{opened++;details.hidden=false;};card.append(button,details);f.el('dev-history').append(card);
  /* 作業の一覧は状態で区切る（2026-11-21）。作業フォルダの全パスは各行の title に残る。 */assert.ok(f.document.querySelectorAll('.piw-history-section').length>=1);assert.ok([...f.document.querySelectorAll('.piw-history-item')].some(el=>el.title.includes('C:/other/project')));
  const row=f.document.querySelector('[data-kind="cli"][data-run-id="r1"]');row.click();assert.equal(opened,1);assert.equal(f.el('ai-more').open,true);assert.equal(f.el('pi-work-title').textContent,'新しい作業');
  const old=row.onclick;f.controller.state.busy=true;old();assert.equal(opened,1);f.controller.state.busy=false;
  f.el('pi-work-history-search').value='C:/other';f.el('pi-work-history-search').dispatchEvent(new f.dom.window.Event('input'));assert.equal(f.document.querySelectorAll('.piw-history-item').length,1);assert.equal(f.document.querySelector('.piw-history-item').dataset.kind,'cli');
});

test('readonly summary separates pending, execution, unverified response, verification results and interruption without HTML',async t=>{
  for(const [override,label,modifier] of [[{status:'running',pendingActions:[{id:'a',tool:'hub_edit',summary:'edit',detail:{path:'file',before:'a',after:'b'}}]},'確認待ち 1件','is-warning'],[{status:'running'},'実行中',''],[{},'返答終了',''],[{verification:{status:'passed'}},'指定検証に合格','is-verified'],[{verification:{status:'failed'}},'返答終了','is-failed'],[{verification:{status:'incomplete'}},'返答終了','is-warning'],[{status:'cancelled'},'中断','is-warning'],[{status:'failed'},'失敗','is-failed']]){
    const hostile='<img src="https://invalid/" onerror="bad()">',f=await fixture(t,{runs:[run({toolCalls:[{name:'hub_read',ok:true,detail:'a.txt'}],...override,workspace:'C:/full/'+hostile,model:hostile})]});f.select('r1');const turn=f.document.querySelector('.piw-turn');
    assert.equal(f.document.querySelector('.piw-work-summary'),null);const process=turn.querySelector('.piw-process');assert.ok(process);assert.equal(process.open,override.status==='running');assert.equal(turn.querySelector('img,script,a'),null);
    assert.equal(f.document.querySelector('.piw-process-mark').classList.contains(override.status==='running'?'is-running':override.status==='failed'||override.status==='cancelled'?'is-failed':'is-ok'),true);
    const verify=turn.querySelector('.piw-verify');if(override.verification)assert.ok(verify.textContent.includes({passed:'合格',failed:'不合格',incomplete:'未完了'}[override.verification.status]));else assert.equal(verify,null);
    if(override.pendingActions){
      assert.match(process.textContent,/確認待ち 1件/);assert.equal(process.querySelector('.piw-approval'),null);const seat=f.el('pi-work-approval-seat');assert.equal(seat.hidden,false);assert.equal(seat.querySelectorAll('.piw-approval pre').length,2);assert.equal(seat.querySelector('.piw-approval .approve').disabled,false);assert.equal(f.document.querySelector('.piw-composer').classList.contains('is-approval-pending'),true);assert.equal(seat.textContent.includes('すべて承認'),false);assert.equal(seat.querySelector('.piw-approval-nav'),null);
    }else{assert.equal(f.el('pi-work-approval-seat').hidden,true);assert.equal(f.document.querySelector('.piw-composer').classList.contains('is-approval-pending'),false);}
  }
});

test('several pending approvals take the composer seat one at a time with paging, per-action decisions and a kept draft',async t=>{
  const pendingActions=['a','b','c'].map(id=>({id,tool:'hub_exec',summary:`command ${id}\nargs: --x`}));
  const f=await fixture(t,{runs:[run({status:'running',pendingActions})]});f.el('pi-work-prompt').value='kept draft';f.select('r1');
  const seat=f.el('pi-work-approval-seat');assert.equal(seat.querySelectorAll('.piw-approval').length,1);assert.match(seat.querySelector('.piw-approval-label').textContent,/確認待ち/);assert.equal(seat.querySelector('.piw-approval-count').textContent,'1/3');assert.match(seat.textContent,/command a/);
  assert.equal(f.document.querySelectorAll('.approve').length>=1,true);assert.equal([...seat.querySelectorAll('button')].some(button=>/すべて|常に|always/i.test(button.textContent)),false);
  const click=label=>[...seat.querySelectorAll('button')].find(button=>button.textContent===label).click();
  click('次へ');assert.equal(seat.querySelector('.piw-approval-count').textContent,'2/3');assert.match(seat.textContent,/command b/);click('次へ');assert.match(seat.textContent,/command c/);
  seat.querySelector('.approve').click();await flush();assert.deepEqual(f.calls.filter(([c])=>c==='pi_work_decide').map(([,args])=>[args.runId,args.actionId,args.approve]),[['r1','c',true]]);
  assert.equal(f.el('pi-work-prompt').value,'kept draft');assert.equal(f.document.querySelector('.piw-composer').classList.contains('is-approval-pending'),false);
});

test('timeline process block keeps manual toggles, collapses finished runs and renders tool previews as text',async t=>{
  const hostile='<img src=x onerror=bad()>';
  const toolCalls=[{name:'hub_exec',ok:true,detail:'node --test',preview:'$ node --test\n'+hostile},{name:'hub_read',ok:false,detail:'a.txt'},{name:'hub_http'}];
  const f=await fixture(t,{runs:[run({id:'r1',status:'running',toolCalls}),run({id:'r2',startedAtMs:2,toolCalls})]});
  f.select('r1');let process=f.document.querySelector('.piw-process');assert.equal(process.open,true);assert.match(process.querySelector('summary').textContent,/作業中 · 3件/);
  assert.deepEqual([...process.querySelectorAll('.piw-trace-glyph')].map(node=>node.textContent),['✓','✗','…']);assert.deepEqual([...process.querySelectorAll('.piw-tool-label')].map(node=>node.textContent),['コマンドを実行：node --test','ファイルを読む：a.txt','通信する']);
  const tool=process.querySelector('details.piw-tool');assert.equal(tool.open,false);assert.equal(tool.querySelector('pre').textContent,'$ node --test\n'+hostile);assert.equal(process.querySelector('img'),null);
  process.open=false;await f.controller.refresh();assert.equal(f.document.querySelector('.piw-process').open,false);
  f.select('r2');process=f.document.querySelector('.piw-process');assert.equal(process.open,false);assert.match(process.querySelector('summary').textContent,/作業しました/);assert.deepEqual([...process.querySelectorAll('.piw-trace-glyph')].map(node=>node.textContent),['✓','✗','■']);
});

test('new-work submit still chooses a workspace, preserves a cancelled draft and never resumes the viewed run',async t=>{
  const f=await fixture(t,{workspace:''});f.el('pi-work-prompt').value='new task';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input'));f.el('pi-work-start').click();await flush();assert.equal(f.el('pi-work-prompt').value,'new task');assert.equal(f.calls.filter(([command])=>command==='pi_work_start').length,0);
  f.pick('C:/selected');f.el('pi-work-start').click();await flush();const request=f.calls.find(([command])=>command==='pi_work_start')[1];assert.equal(request.workspace,'C:/selected');assert.equal(request.prompt,'new task');assert.equal(Object.hasOwn(request,'resumeRunId'),false);
});


test('automatic verification progress shows rounds used of the cap, and only for numeric values',async t=>{
  for(const [verification,text] of [[{status:'failed',attempts:3,limit:5},'指定検証: 不合格（3/5回）'],[{status:'passed',attempts:1,limit:5},'指定検証: 合格（1/5回）'],[{status:'running',attempts:9,limit:5},'指定検証: 実行中（5/5回）'],[{status:'passed',attempts:1},'指定検証: 合格'],[{status:'passed',attempts:'1',limit:'5'},'指定検証: 合格'],[{status:'passed',attempts:1,limit:0},'指定検証: 合格']]){
    const f=await fixture(t,{runs:[run({verification})]});f.select('r1');
    assert.equal(f.document.querySelector('.piw-verify').textContent,text);
  }
});
test('unknown verification enums including inherited keys remain unverified literal state',async t=>{
  for(const status of ['constructor','__proto__','toString','unknown']){
    const f=await fixture(t,{runs:[run({verification:{status}})]});f.select('r1');
    const verify=f.document.querySelector('.piw-verify');assert.equal(verify.textContent,'指定検証: 状態不明');assert.equal(verify.classList.contains('is-ok'),false);assert.ok(!f.document.querySelector('.piw-turn').textContent.includes('function'));
  }
});

test('compact summary avoids repeated model/status/verification while preserving actual outcome usage and diagnostics',async t=>{
  const f=await fixture(t,{runs:[run({verification:{status:'passed'},usage:{input:12,output:34},allowExec:true,outcome:{ok:false,exitCode:7,error:'explicit failure'},stderrTail:'diagnostic tail'})]});f.select('r1');const turn=f.document.querySelector('.piw-turn'),text=turn.textContent;
  assert.equal(text.includes('ollama/model'),false);assert.equal(text.split('指定検証: 合格').length-1,1);assert.ok(text.includes('トークン 入力 12 · 出力 34'));assert.ok(text.includes('書き込み都度承認'));assert.ok(text.includes('実行失敗 · exit 7'));assert.ok(text.includes('explicit failure'));assert.ok(turn.querySelector('.piw-process .piw-stderr').textContent.includes('diagnostic tail'));assert.equal(turn.querySelectorAll('.piw-work-summary').length,0);
});


test('historical epoch zero is valid and out-of-range or missing dates do not crash selected turns or live elapsed',async t=>{
  for(const status of ['done','running'])for(const timestamp of [0,Number.MAX_SAFE_INTEGER,NaN,undefined]){
    const f=await fixture(t,{runs:[run({status,startedAtMs:timestamp})]});f.select('r1');const meta=f.document.querySelector('.piw-turn > .piw-meta');assert.ok(meta);
    if(status==='running')assert.match(meta.textContent,/^\d+秒$/);else if(timestamp===0)assert.match(meta.textContent,/1970/);else assert.equal(meta.textContent,'日時不明');
    assert.equal(f.el('pi-work-error').textContent,'');
  }
});



const changeRunId='11111111-1111-4111-8111-111111111111',changeId='22222222-2222-4222-8222-222222222222';
const bodyHash=body=>createHash('sha256').update(body).digest('hex');
function changedRun(){
  const item={id:changeId,path:'src/changed.txt',kind:'modified',beforeSha256:bodyHash('before'),afterSha256:bodyHash('after'),status:'available'};
  const record=run({id:changeRunId,changes:{coverage:'hub_file_tools',baseline:'before_first_write',status:'tracked',reason:null,untrackedCommands:false,items:[item]}});
  const response={runId:changeRunId,changeId,path:item.path,before:'before',after:'after',beforeSha256:item.beforeSha256,afterSha256:item.afterSha256,status:'available',currentState:'matches',coverage:'hub_file_tools',baseline:'before_first_write'};
  return {record,response};
}
const settled=()=>new Promise(resolve=>setTimeout(resolve,25));
test('selected-run diff is explicit and survives history refresh without re-fetching private bodies',async t=>{
  const {record,response}=changedRun(),f=await fixture(t,{runs:[record],diff:()=>response});f.select(record.id);
  assert.equal(f.calls.filter(([name])=>name==='pi_work_diff').length,1);
  const panel=f.document.querySelector('.piw-changes');panel.querySelector('button').click();for(let i=0;i<80&&!/before/.test(panel.querySelector('.piw-change-diff')?.textContent??'');i++)await settled();
  assert.match(panel.querySelector('.piw-change-diff').textContent,/before.*after/s);
  assert.deepEqual(f.calls.filter(([name])=>name==='pi_work_diff'),[['pi_work_diff',{runId:record.id,changeId}],['pi_work_diff',{runId:record.id,changeId}]]);
  record.finalOutput='new result';await f.controller.refresh();
  assert.equal(f.document.querySelector('.piw-changes'),panel);assert.match(panel.textContent,/before.*after/s);
  assert.equal(f.calls.filter(([name])=>name==='pi_work_diff').length,2);
});
test('changing the selected run destroys a pending diff and ignores its late response',async t=>{
  const {record,response}=changedRun();let deliver;const pending=new Promise(resolve=>{deliver=resolve;}),f=await fixture(t,{runs:[record,run()],diff:()=>pending});f.select(record.id);
  const panel=f.document.querySelector('.piw-changes');panel.querySelector('button').click();await flush();f.select('r1');deliver(response);await settled();
  assert.equal(panel.isConnected,false);assert.equal(panel.textContent,'');assert.equal(f.document.querySelector('.piw-change-diff'),null);
  assert.equal(f.document.querySelector('#pi-work-diff .piw-changes').textContent.includes('旧記録'),true);
});
test('leaving AI discards an in-flight private diff even when returning to the same run',async t=>{
  const {record,response}=changedRun();let deliver;const pending=new Promise(resolve=>{deliver=resolve;}),f=await fixture(t,{runs:[record],diff:()=>pending});f.select(record.id);
  const panel=f.document.querySelector('.piw-changes');panel.querySelector('button').click();await flush();f.view('feed');f.view('ai');await flush();deliver(response);await settled();
  assert.equal(panel.isConnected,false);assert.equal(panel.textContent,'');const fresh=f.document.querySelector('.piw-changes');assert.ok(fresh);assert.notEqual(fresh,panel);assert.equal(fresh.querySelector('.piw-change-diff').textContent,'');
  assert.equal(f.calls.filter(([name])=>name==='pi_work_diff').length,3);
});

test('permission presets only set the hidden checkboxes that pi_work_start sends; write needs the inline confirm',async t=>{
  const f=await fixture(t,{runs:[]});const preset=id=>f.document.querySelector(`#pi-work-perm-popover [data-preset="${id}"]`);
  assert.equal(f.el('pi-work-perm-chip-label').textContent,'都度承認');
  preset('write').click();assert.equal(f.el('pi-work-allow-write').checked,false);assert.equal(f.el('pi-work-write-confirm').hidden,false);
  preset('tools').click();assert.deepEqual(['write','exec','http'].map(id=>f.el('pi-work-allow-'+id).checked),[false,true,true]);assert.equal(f.el('pi-work-perm-chip-label').textContent,'コマンドと通信を使う');
  preset('write').click();f.el('pi-work-write-confirm-ok').click();assert.deepEqual(['write','exec','http'].map(id=>f.el('pi-work-allow-'+id).checked),[true,false,false]);
  f.el('pi-work-prompt').value='作業';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input'));f.el('pi-work-start').click();await flush();
  const request=f.calls.find(([command])=>command==='pi_work_start')[1];assert.deepEqual([request.allowWrite,request.allowExec,request.allowHttp],[true,false,false]);
});

test('permission presets are locked while a run is live and the draft check keeps a verifier hint',async t=>{
  const f=await fixture(t,{runs:[run({status:'running'})]});await flush();
  assert.equal(f.el('pi-work-perm-lock').hidden,false);assert.equal(f.document.querySelector('#pi-work-perm-popover [data-preset="tools"]').disabled,true);
  f.document.querySelector('#pi-work-perm-popover [data-preset="tools"]').click();assert.equal(f.el('pi-work-allow-exec').checked,false);
});

test('interrupted sessions get a 中断 badge, show their calls with 再実行/閉じる, and re-run only after the click through resumeRunId',async t=>{
  const item={runId:'r1',workspace:'C:/work/project',retryAutomatically:[{callId:'c1',name:'hub_read',detail:'a.txt'}],interrupted:[{callId:'c2',name:'hub_write',detail:'b.txt'}],pendingApprovals:[{id:'p1',tool:'hub_exec',summary:'npm test'}]};
  const f=await fixture(t,{runs:[run({status:'failed'})],interrupted:[item]});await flush();
  assert.equal(f.document.querySelector('.piw-history-item[data-run-id="r1"] .piw-history-badge').textContent,'中断');
  f.select('r1');await flush();
  const panel=f.document.querySelector('.piw-interrupted');assert.ok(panel);
  assert.deepEqual([...panel.querySelectorAll('li code')].map(n=>n.textContent),['hub_write','hub_read','hub_exec']);
  assert.equal(panel.querySelector('li[data-kind="approval"] small').textContent,'承認待ち');
  assert.equal(panel.querySelector('.approve'),null,'no approval control in the interrupted list');
  assert.equal(f.calls.some(([c])=>c==='pi_work_start'),false,'nothing re-runs by itself');
  panel.querySelector('.piw-interrupted-rerun').click();await flush();
  const start=f.calls.find(([c])=>c==='pi_work_start')[1];
  assert.equal(start.resumeRunId,'r1');assert.equal(start.allowWrite,false);assert.equal(start.allowExec,false);
});

test('閉じる dismisses an interrupted session without starting anything, and the badge goes away',async t=>{
  const f=await fixture(t,{runs:[run({status:'failed'})],interrupted:[{runId:'r1',workspace:'C:/work/project',retryAutomatically:[],interrupted:[{callId:'c',name:'hub_write',detail:''}],pendingApprovals:[]}]});await flush();
  f.select('r1');await flush();
  f.document.querySelector('.piw-interrupted-dismiss').click();await flush();
  assert.deepEqual(f.calls.find(([c])=>c==='pi_work_interrupted_dismiss')[1],{runId:'r1'});
  assert.equal(f.calls.some(([c])=>c==='pi_work_start'),false);
  assert.equal(f.document.querySelector('.piw-interrupted'),null);assert.equal(f.document.querySelector('.piw-history-badge'),null);
});

test('a run with compaction shows one muted line and nothing else',async t=>{
  const f=await fixture(t,{runs:[run({compaction:{phase:'done',count:1,line:'会話を要約しました',tokensBefore:9000,tokensAfter:2000}})]});
  f.select('r1');await flush();
  const note=f.document.querySelector('.piw-compaction');assert.equal(note.textContent,'会話を要約しました');assert.ok(note.querySelector('svg'));
});

// 目標：最初の回は進め方の指示つきで始まり、AI が「続きあり」と報告した回のあとだけ、同じ権限で次の回が自動で始まる。
const goalStarts=f=>f.calls.filter(([command])=>command==='pi_work_start').map(([,args])=>args);
async function startGoal(t,runs){
  const f=await fixture(t,{runs});f.startIds(['g1','g2','g3','g4','g5','g6']);
  f.el('pi-work-goal').click();assert.equal(f.el('pi-work-goal').getAttribute('aria-pressed'),'true');assert.equal(f.el('pi-work-prompt').placeholder,'達成したい目標を入力');
  f.el('pi-work-allow-write').checked=true;
  f.el('pi-work-prompt').value='READMEを直す';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input'));f.el('pi-work-start').click();await flush();
  return f;
}
const finishRound=async(f,runs,id,finalOutput,overrides={})=>{const done=run({id,status:'done',prompt:'x',finalOutput,...overrides}),at=runs.findIndex(item=>item.id===id);if(at>=0)runs[at]=done;else runs.push(done);await f.controller.poll();await flush();await flush();};
test('a goal starts with the instructions, shows only the goal, and continues with the same permissions after 続きあり',async t=>{
  const runs=[],f=await startGoal(t,runs);
  const [first]=goalStarts(f);
  assert.ok(first.prompt.startsWith('READMEを直す\n\n'+goal.GOAL_INSTRUCTION_MARK));assert.equal(first.allowWrite,true);assert.equal(Object.hasOwn(first,'resumeRunId'),false);
  assert.equal(f.el('pi-work-goal').getAttribute('aria-pressed'),'false');
  assert.equal(f.el('pi-work-goal-panel').hidden,false);assert.equal(f.document.querySelector('.piw-goal-text').textContent,'READMEを直す');
  assert.equal(f.document.querySelector('.piw-bubble').textContent,'READMEを直す');
  await finishRound(f,runs,'g1','- [x] 調べる\n- [ ] 直す\n目標の状態: 続きあり');
  const starts=goalStarts(f);assert.equal(starts.length,2);
  assert.equal(starts[1].resumeRunId,'g1');assert.equal(starts[1].prompt,goal.GOAL_CONTINUE_PROMPT);assert.equal(starts[1].allowWrite,true);assert.equal(starts[1].allowExec,false);assert.equal(Object.hasOwn(starts[1],'bestOf'),false);
  assert.equal(f.document.querySelector('.piw-goal-state').textContent,'2 / 5 回目');
  assert.deepEqual([...f.document.querySelectorAll('.piw-goal-step')].map(item=>[item.classList.contains('is-done'),item.lastChild.textContent]),[[true,'調べる'],[false,'直す']]);
  await finishRound(f,runs,'g2','- [x] 調べる\n- [x] 直す\n目標の状態: 完了');
  assert.equal(goalStarts(f).length,2);assert.equal(f.el('pi-work-goal-panel').dataset.status,'done');assert.equal(f.document.querySelector('.piw-goal-state').textContent,'完了');
  f.document.querySelector('.piw-goal-actions button').click();await flush();assert.equal(f.el('pi-work-goal-panel').hidden,true);
});
test('a goal does not continue after silence, a failure, a pending approval, or the stop button, and stops at the cap',async t=>{
  for(const [output,overrides,reason] of [['できました',{},/報告しませんでした/],['- [ ] a\n目標の状態: 続きあり',{status:'failed'},/失敗/],['何が要るか\n目標の状態: 確認待ち',{},/確認が要ります/]]){
    const runs=[],f=await startGoal(t,runs);await finishRound(f,runs,'g1',output,overrides);
    assert.equal(goalStarts(f).length,1);assert.match(f.document.querySelector('.piw-goal-state').textContent,reason);
  }
  { const runs=[],f=await startGoal(t,runs);
    await finishRound(f,runs,'g1','- [ ] a\n目標の状態: 続きあり',{pendingActions:[{id:'a1',tool:'write_file',summary:'x'}]});
    assert.equal(goalStarts(f).length,1);assert.equal(f.el('pi-work-goal-panel').dataset.status,'active'); }
  { const runs=[],f=await startGoal(t,runs);
    f.document.querySelector('.piw-goal-actions button').click();await flush();
    await finishRound(f,runs,'g1','- [ ] a\n目標の状態: 続きあり');
    assert.equal(goalStarts(f).length,1);assert.equal(f.document.querySelector('.piw-goal-state').textContent,'止めました'); }
  { const runs=[],f=await startGoal(t,runs);
    for(const id of ['g1','g2','g3','g4','g5'])await finishRound(f,runs,id,'- [ ] a\n目標の状態: 続きあり');
    assert.equal(goalStarts(f).length,5);assert.match(f.document.querySelector('.piw-goal-state').textContent,/上限（5回）/); }
});
test('an ordinary request is untouched by the goal switch being off',async t=>{
  const f=await fixture(t,{runs:[]});f.el('pi-work-prompt').value='ふつうの依頼';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input'));f.el('pi-work-start').click();await flush();
  assert.equal(goalStarts(f)[0].prompt,'ふつうの依頼');assert.equal(f.el('pi-work-goal-panel').hidden,true);
});

test('Codex is offered only when the backend reports it, and a new run then starts with that engine and no widened permissions',async t=>{
  const none=await fixture(t,{runs:[]});
  assert.equal(none.el('pi-work-engine-wrap').hidden,true);assert.deepEqual([...none.el('pi-work-engine-choice').options].map(option=>option.value),['']);
  const f=await fixture(t,{runs:[],codex:{id:'codex',label:'Codex',available:true,version:'0.155.1',reason:null,detail:null}});
  assert.equal(f.el('pi-work-engine-wrap').hidden,false);
  assert.deepEqual([...f.el('pi-work-engine-choice').options].map(option=>option.value),['','codex']);
  assert.match(f.el('pi-work-engine-note').textContent,/1件ずつ確認/);
  f.el('pi-work-allow-write').checked=true;f.el('pi-work-allow-exec').checked=true;
  f.el('pi-work-engine-choice').value='codex';
  f.el('pi-work-prompt').value='READMEを直す';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input'));f.el('pi-work-start').click();await flush();
  const request=f.calls.find(([command])=>command==='pi_work_start')[1];
  assert.equal(request.engine,'codex');assert.deepEqual([request.allowWrite,request.allowExec,request.allowHttp],[false,false,false]);assert.equal(Object.hasOwn(request,'model'),false);
  const standard=await fixture(t,{runs:[],codex:{id:'codex',label:'Codex',available:true,version:'0.155.1'}});
  standard.el('pi-work-prompt').value='別の作業';standard.el('pi-work-prompt').dispatchEvent(new standard.dom.window.Event('input'));standard.el('pi-work-start').click();await flush();
  assert.equal(standard.calls.find(([command])=>command==='pi_work_start')[1].engine,'thin','standard stays the default');
});
test('a Codex approval uses the existing approval seat and shows the command it will run',()=>{
  const {document}=new JSDOM('').window;const decided=[];
  const root=renderPiApproval({document,run:{id:'r1',model:'codex',workspace:'C:/work'},action:{id:'a1',tool:'codex_command',summary:'コマンドを実行: cargo build',detail:{command:'cargo build',text:'cargo build\n\nビルドします'}},onDecide:(...args)=>decided.push(args)});
  assert.equal(root.dataset.kind,'command');assert.match(root.textContent,/cargo build/);assert.equal(root.querySelector('summary').textContent,'実行するコマンド');
  root.querySelector('button.deny').click();root.querySelector('button.approve').click();
  assert.deepEqual(decided,[['r1','a1',false],['r1','a1',true]]);
  const files=renderPiApproval({document,run:{id:'r1',model:'codex',workspace:'C:/work'},action:{id:'a2',tool:'codex_file_change',summary:'ファイルを変更: a.txt',detail:{paths:['a.txt'],text:'a.txt\n+x'}}});
  assert.equal(files.querySelector('summary').textContent,'変更の内容');assert.equal(files.querySelector('button.approve').disabled,false);
});
test('Claude Code is offered next to Codex, a new run starts with it, and it may resume its own run',async t=>{
  const row={id:'claude',label:'Claude Code',available:true,version:'2.1.322',reason:null,detail:null};
  const f=await fixture(t,{runs:[],codex:{id:'codex',available:true,version:'0.155.1'},claude:row});await flush();
  assert.deepEqual([...f.el('pi-work-engine-choice').options].map(option=>option.value),['','codex','claude']);
  assert.equal(f.el('pi-work-engine-choice').options[2].textContent,'Claude Code 2.1.322');
  f.el('pi-work-allow-write').checked=true;f.el('pi-work-allow-exec').checked=true;
  f.el('pi-work-engine-choice').value='claude';
  f.el('pi-work-prompt').value='READMEを直す';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input'));f.el('pi-work-start').click();await flush();
  const request=f.calls.find(([command])=>command==='pi_work_start')[1];
  assert.equal(request.engine,'claude');assert.deepEqual([request.allowWrite,request.allowExec,request.allowHttp],[false,false,false]);
  const only=await fixture(t,{runs:[],claude:row});await flush();
  assert.deepEqual([...only.el('pi-work-engine-choice').options].map(option=>option.value),['','claude']);
  assert.equal(only.el('pi-work-engine-wrap').hidden,false);
  const off=await fixture(t,{runs:[],claude:{id:'claude',available:false,reason:'claude_not_installed',detail:'x'}});await flush();
  assert.equal(off.el('pi-work-engine-wrap').hidden,true);
});
test('a Claude Code approval uses the same seat as Codex and shows what will run or change',()=>{
  const {document}=new JSDOM('').window;const decided=[];
  const root=renderPiApproval({document,run:{id:'r1',model:'claude/sonnet',workspace:'C:/work'},action:{id:'a1',tool:'claude_command',summary:'コマンドを実行: cargo build',detail:{command:'cargo build',text:'cargo build'}},onDecide:(...args)=>decided.push(args)});
  assert.equal(root.dataset.kind,'command');assert.equal(root.querySelector('summary').textContent,'実行するコマンド');
  assert.equal(root.querySelectorAll('button.approve').length,1,'one yes for one action; no allow-all');
  root.querySelector('button.deny').click();root.querySelector('button.approve').click();
  assert.deepEqual(decided,[['r1','a1',false],['r1','a1',true]]);
  const files=renderPiApproval({document,run:{id:'r1',model:'claude/sonnet',workspace:'C:/work'},action:{id:'a2',tool:'claude_file_change',summary:'ファイルを変更: a.txt',detail:{paths:['a.txt'],text:'a.txt\n- a\n+ b'}}});
  assert.equal(files.querySelector('summary').textContent,'変更の内容');assert.match(files.textContent,/\+ b/);
  assert.equal(piView.toolKind('claude_command'),'command');assert.equal(piView.toolKind('claude_file_change'),'edit');assert.equal(piView.toolKind('claude_read'),'read');
});

// ---- 作業の画面の作り直し（2026-11-21, docs/t3code-merge/WORK-REDESIGN.md） ----
const key=(f,init)=>f.el('pi-work-prompt').dispatchEvent(new f.dom.window.KeyboardEvent('keydown',{bubbles:true,cancelable:true,...init}));
const starts=f=>f.calls.filter(([command])=>command==='pi_work_start');
test('the run list exists once, in the left column markup, and no run list is rendered under the composer',async t=>{
  const f=await fixture(t,{runs:[run({id:'a',status:'running'}),run({id:'b',startedAtMs:2}),run({id:'c',startedAtMs:3})]});
  assert.equal(f.document.querySelectorAll('#pi-work-history').length,1);assert.equal(f.document.querySelectorAll('.piw-history-list').length,1);
  assert.equal(f.document.querySelectorAll('.piw-history-item[data-kind="hub"]').length,3);
  f.el('pi-work-new').click();await flush();
  assert.equal(f.document.querySelector('.piw-shell').classList.contains('is-new'),true);
  assert.equal(f.document.querySelector('#pi-work .piw-empty-recent, #pi-work .piw-empty-recent-item'),null);
  assert.equal(f.document.querySelectorAll('#pi-work-timeline button').length,0);
  assert.equal(f.document.querySelectorAll('.piw-history-item').length,3);assert.equal(f.document.querySelector('#pi-work').contains(f.el('pi-work-history')),false);
});
test('the list is split into 確認待ち / 動いている / 終わった with a status dot only where it carries meaning',async t=>{
  const pendingActions=[{id:'p',tool:'hub_exec',summary:'command x'}];
  const f=await fixture(t,{runs:[run({id:'wait',status:'running',pendingActions,startedAtMs:5}),run({id:'live',status:'running',startedAtMs:4}),run({id:'ok',startedAtMs:3}),run({id:'bad',status:'failed',startedAtMs:2}),run({id:'stop',status:'cancelled',startedAtMs:1})]});
  const sections=[...f.document.querySelectorAll('.piw-history-section')];
  assert.deepEqual(sections.map(node=>node.querySelector('.piw-history-section-title').textContent),['確認待ち','動いている','終わった']);
  assert.deepEqual(sections.map(node=>[...node.querySelectorAll('.piw-history-item')].map(item=>item.dataset.runId)),[['wait'],['live'],['ok','bad','stop']]);
  const tone=id=>f.document.querySelector(`.piw-history-item[data-run-id="${id}"] .piw-history-dot`).dataset.tone;
  assert.deepEqual(['wait','live','ok','bad','stop'].map(tone),['approval','running','none','failed','none']);
  assert.equal(f.document.querySelectorAll('.piw-history-count').length,0);
});
test('run titles drop 「作業フォルダに」 style boilerplate and stay short; the full request stays in the tooltip',async t=>{
  const long='作業フォルダの中の'+'とても長い依頼の続き'.repeat(10);
  const f=await fixture(t,{runs:[run({id:'a',prompt:'作業フォルダに README.md を作って',startedAtMs:3}),run({id:'b',prompt:long,startedAtMs:2}),run({id:'c',prompt:'以下の作業をお願いします: ログイン画面を直す。そのあとテストも',startedAtMs:1})]});
  const row=id=>f.document.querySelector(`.piw-history-item[data-run-id="${id}"]`);
  assert.equal(row('a').querySelector('.piw-history-title').textContent,'README.md を作って');assert.equal(row('a').title.split('\n')[0],'作業フォルダに README.md を作って');
  assert.ok([...row('b').querySelector('.piw-history-title').textContent].length<=40);assert.equal(row('b').querySelector('.piw-history-title').textContent.startsWith('作業フォルダ'),false);
  assert.equal(row('c').querySelector('.piw-history-title').textContent,'ログイン画面を直す');
  f.select('a');assert.equal(f.el('pi-work-title').textContent,'README.md を作って');
});
test('a pending approval shows as one inline row with 断る and 許す only, and a decision goes to pi_work_decide for that action',async t=>{
  const pendingActions=[{id:'p1',tool:'hub_exec',summary:'npm test'}];
  const f=await fixture(t,{runs:[run({status:'running',pendingActions})]});f.select('r1');
  const seat=f.el('pi-work-approval-seat');assert.equal(seat.hidden,false);assert.ok(seat.closest('#pi-work'));
  assert.deepEqual([...seat.querySelectorAll('.actions button')].map(button=>button.textContent),['断る','許す']);
  assert.equal(seat.querySelector('.piw-approval-target').textContent,'npm test');
  assert.equal(/すべて|全部|常に|毎回|always|allow all/i.test(seat.textContent),false);
  assert.equal(f.document.querySelector('.piw-composer').hidden,false);
  seat.querySelector('.deny').click();await flush();assert.deepEqual(f.calls.filter(([c])=>c==='pi_work_decide').map(([,args])=>[args.runId,args.actionId,args.approve]),[['r1','p1',false]]);
  assert.equal(f.document.querySelector('[data-preset="all"], [data-preset="full"], [data-preset="auto"]'),null);
});
test('composer: Enter sends, Shift+Enter and IME-composing Enter do not, and the input grows from 2 rows up to 208px',async t=>{
  const f=await fixture(t,{runs:[]}),prompt=f.el('pi-work-prompt');
  assert.equal(prompt.rows,2);
  prompt.value='作業をお願いします';prompt.dispatchEvent(new f.dom.window.Event('input',{bubbles:true}));
  key(f,{key:'Enter',shiftKey:true});await flush();assert.equal(starts(f).length,0);
  key(f,{key:'Enter',isComposing:true});await flush();assert.equal(starts(f).length,0);
  key(f,{key:'Enter',keyCode:229});await flush();assert.equal(starts(f).length,0);
  const entered=new f.dom.window.KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true});prompt.dispatchEvent(entered);await flush();
  assert.equal(entered.defaultPrevented,true);assert.equal(starts(f).length,1);assert.equal(starts(f)[0][1].prompt,'作業をお願いします');
  Object.defineProperty(prompt,'scrollHeight',{configurable:true,value:900});prompt.dispatchEvent(new f.dom.window.Event('input',{bubbles:true}));assert.equal(prompt.style.height,'208px');
});
test('new run: heading 「何をしますか？」 and the composer share the centred state, which ends after the first send',async t=>{
  const f=await fixture(t,{runs:[]}),shell=f.document.querySelector('.piw-shell');
  assert.equal(shell.classList.contains('is-new'),true);assert.equal(f.el('pi-work-timeline').querySelector('.piw-empty strong').textContent,'何をしますか？');
  assert.ok(shell.querySelector('.piw-composer'));assert.equal(f.document.querySelector('.piw-folder-line #pi-work-composer-workspace')!==null,true);
  f.el('pi-work-prompt').value='はじめる';f.el('pi-work-prompt').dispatchEvent(new f.dom.window.Event('input',{bubbles:true}));f.el('pi-work-start').click();await flush();await flush();
  assert.equal(starts(f).length,1);assert.equal(shell.classList.contains('is-new'),false);assert.equal(f.document.querySelector('.piw-bubble').textContent,'はじめる');
});
test('the composer strip: 目標 on the left; 確認の方式, model/engine and send on the right; the folder is a small line under the card',async t=>{
  const f=await fixture(t,{runs:[],codex:{id:'codex',available:true,version:'0.1.2'}});await flush();
  const bar=f.document.querySelector('.piw-composer-bar'),start=bar.querySelector('.piw-bar-start'),end=bar.querySelector('.piw-bar-end');
  assert.ok(start.querySelector('#pi-work-goal'));assert.equal(start.querySelector('#pi-work-composer-workspace'),null);
  assert.deepEqual([...end.querySelectorAll('.piw-pop > button')].map(button=>button.id),['pi-work-perm-chip','pi-work-model-chip']);
  assert.ok(end.querySelector('#pi-work-start'));assert.ok(end.querySelector('#pi-work-cancel'));
  assert.ok(f.el('pi-work-model-popover').contains(f.el('pi-work-engine-choice')));assert.deepEqual([...f.el('pi-work-engine-choice').options].map(option=>option.value),['','codex']);
  assert.equal(f.el('pi-work-perm-chip').getAttribute('aria-label').startsWith('確認の方式'),true);
  assert.equal(f.document.querySelector('.piw-composer').contains(f.el('pi-work-composer-workspace')),false);
});
test('turns: the user message is a bubble, tool rows are one-line icon + muted label + chevron, a finished turn folds into 「〇分〇秒 作業しました」',async t=>{
  const toolCalls=[{name:'hub_exec',ok:true,detail:'npm test',preview:'ok'},{name:'hub_edit',ok:true,detail:'src/a.ts'}];
  const f=await fixture(t,{runs:[run({id:'r1',startedAtMs:1000,endedAtMs:73000,toolCalls,finalOutput:'終わりました'})]});f.select('r1');
  const process=f.document.querySelector('.piw-process');assert.equal(process.open,false);assert.equal(process.querySelector('summary .piw-process-text').textContent,'1分12秒 作業しました');
  const rows=[...process.querySelectorAll('.piw-trace > li')];assert.equal(rows.length,2);
  assert.ok(rows[0].querySelector('.piw-tool-icon'));assert.equal(rows[0].querySelector('.piw-tool-label').textContent,'コマンドを実行：npm test');assert.ok(rows[0].querySelector('details.piw-tool .piw-chevron'));
  assert.equal(rows[1].querySelector('.piw-tool-label').textContent,'ファイルを編集：src/a.ts');
  assert.equal(f.document.querySelector('.piw-answer').textContent,'終わりました');assert.equal(f.document.querySelector('.piw-bubble').textContent,'依頼1');
});
test('変更 opens the diff in the right column from the existing diff data; 詳細 shares the column; neither is open by default',async t=>{
  const {record}=changedRun(),f=await fixture(t,{runs:[record]});f.select(record.id);
  const diff=f.el('pi-work-diff'),rail=f.el('pi-work-rail'),shell=f.document.querySelector('.piw-shell');
  assert.equal(diff.hidden,true);assert.equal(rail.hidden,true);assert.equal(f.el('pi-work-toggle-diff').hidden,false);
  assert.match(f.document.querySelector('.piw-changes-summary').textContent,/個のファイルを変更/);
  f.el('pi-work-toggle-diff').click();assert.equal(diff.hidden,false);assert.equal(rail.hidden,true);assert.equal(shell.classList.contains('has-diff'),true);assert.ok(diff.querySelector('.piw-changes'));
  f.el('pi-work-toggle-detail').click();assert.equal(diff.hidden,true);assert.equal(rail.hidden,false);assert.equal(f.el('pi-work-toggle-diff').getAttribute('aria-pressed'),'false');
  f.document.querySelector('.piw-changes-open').click();assert.equal(diff.hidden,false);assert.equal(rail.hidden,true);
});
test('the top bar breadcrumb renames a run on click and the new name reaches the list',async t=>{
  const f=await fixture(t,{runs:[run({id:'r1',prompt:'作業フォルダに古い題'})]});f.select('r1');
  f.el('pi-work-title').click();const input=f.el('pi-work-title').querySelector('input');assert.ok(input);input.value='新しい題';
  input.dispatchEvent(new f.dom.window.KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true}));await flush();
  assert.equal(f.el('pi-work-title').textContent,'新しい題');assert.equal(f.document.querySelector('.piw-history-item[data-run-id="r1"] .piw-history-title').textContent,'新しい題');
});

test('with no usable model the composer shows the no-connection bar and a disabled send with that reason; a usable one does not',async t=>{
  const none=await fixture(t,{runs:[],catalog:{models:['ollama/qwen2.5:3b'],default:'ollama/qwen2.5:3b',defaultSource:'fallback',ready:[]}});await flush();
  none.el('pi-work-prompt').value='依頼';none.el('pi-work-prompt').dispatchEvent(new none.dom.window.Event('input',{bubbles:true}));
  assert.equal(none.el('pi-work-noconn').hidden,false);assert.match(none.el('pi-work-noconn').textContent,/AIの接続がありません/);
  assert.equal(none.el('pi-work-start').disabled,true);assert.equal(none.el('pi-work-start').title,'AIの接続がありません');
  const ok=await fixture(t,{runs:[],catalog:{models:['ollama/qwen2.5:3b'],default:'ollama/qwen2.5:3b',defaultSource:'local',ready:['ollama/qwen2.5:3b']}});await flush();
  assert.equal(ok.el('pi-work-noconn').hidden,true);
});

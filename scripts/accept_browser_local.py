#!/usr/bin/env python3
"""Real Chromium + Blue Dragon, fixed local page, simulated provider. No live targets."""
import argparse,hashlib,http.server,json,os,pathlib,select,subprocess,tempfile,threading,time
def fixture_env(home):
 env={k:v for k,v in os.environ.items() if k.upper() in {'PATH','SYSTEMROOT','WINDIR','TMP','TEMP','COMSPEC','PATHEXT'}}
 env.update(HOME=str(home),BLUE_DRAGON_HOME=str(home/'state'),NO_COLOR='1',TERM='dumb')
 return env
p=argparse.ArgumentParser();p.add_argument('binary',type=pathlib.Path);p.add_argument('--chromium',default='/usr/bin/chromium');a=p.parse_args();binary=a.binary.resolve()
with tempfile.TemporaryDirectory(prefix='blue-browser-local-') as td:
 root=pathlib.Path(td);work=root/'work';work.mkdir();packets=[];gets=[];sequence=0;capture_id=None;read_done=False;gallery_step=None
 script=(b'/* loopback test */\n'*14000)+b'const fixtureValue = 1;\n'
 assert len(script)>128_000

 class Local(http.server.BaseHTTPRequestHandler):
  def log_message(self,*_):pass
  def do_GET(self):
   gets.append(self.path)
   if self.path=='/fixture.js':
    self.send_response(200);self.send_header('Content-Type','application/javascript')
    self.send_header('Content-Length',str(len(script)));self.end_headers();self.wfile.write(script);return
   body=(b'<title>After</title><h1>Reached</h1>' if self.path=='/done' else b'<title>Before</title><h1>Start</h1><input id="name"><button id="preview" onclick="document.querySelector(&quot;output&quot;).textContent=document.querySelector(&quot;#name&quot;).value">Preview</button><output>Waiting</output><a id="next" href="/done">Next</a><script src="/fixture.js"></script>')
   if self.path == '/gallery':
    body=b'''<title>Gallery</title><button id="orange"><img src="a.svg">Orange circle</button>
<button id="blue"><img src="b.svg">Blue triangle</button><dialog id="viewer"><img src="a.svg"><form method="dialog"><button>Close</button></form></dialog>
<script>window.visits=[];for(const id of ['orange','blue'])document.getElementById(id).onclick=()=>{visits.push(id);viewer.showModal()}</script>'''
   self.send_response(200);self.send_header('Content-Type','text/html');self.end_headers();self.wfile.write(body)
  def do_POST(self):
   global sequence,read_done,gallery_step
   q=json.loads(self.rfile.read(int(self.headers['Content-Length'])));packets.append(q)
   calls=[('snapshot',{'compact':True}),('click',{'selector':'#next'}),('wait_for',{'selector':'h1','text':'Reached'}),('snapshot',{'compact':True,'selector':'h1'})]
   m={'role':'assistant','content':'Observed final page: After, heading Reached. No further interaction.'}
   if gallery_step is None and capture_id is None and sequence<len(calls):
    action,args=calls[sequence];args['action']=action
    advertised={t['function']['name'] for t in q.get('tools',[])}
    name='browser' if 'browser' in advertised else 'discover_tools'
    m={'role':'assistant','content':None,'tool_calls':[{'id':'b'+str(len(packets)),'type':'function','function':{'name':name,'arguments':json.dumps(args if name=='browser' else {'names':['browser']})}}]}
    if name=='browser':sequence+=1
   if capture_id is not None:
    if read_done:
     m={'role':'assistant','content':'Read the local fixture: /* loopback test */.'}
    else:
     tool_results=[json.loads(msg['content']) for msg in q['messages'] if msg.get('role')=='tool']
     receipt=next((r['local_read'] for r in reversed(tool_results) if r.get('request_id')==capture_id and r.get('saved_to_disk') and 'local_read' in r),None)
     name,args=('browser',dict(action='save_response',request_id=capture_id,path='capture/saved.js')) if receipt is None else (receipt['tool'],receipt['arguments'])
     advertised={t['function']['name'] for t in q.get('tools',[])}
     if name not in advertised:name,args='discover_tools',{'names':[name]}
     m={'role':'assistant','content':None,'tool_calls':[{'id':'capture'+str(len(packets)),'type':'function','function':{'name':name,'arguments':json.dumps(args)}}]}
     read_done=name=='read_file_window'
   if gallery_step is not None:
    see = ('evaluate', {'expression':"document.querySelector('dialog').open"})
    click = lambda selector: ('click', {'selector':selector})
    # Replay the bad provider proposal with a CSS alias after confirmed closure.
    gallery_calls=[see,click('#orange'),see,click('dialog button'),see,None,click('button#orange'),click('#blue'),see,click('dialog button'),see]
    if gallery_step==5:
     notes=next(m['content'] for m in q['messages'] if 'next_gallery_observation' in str(m.get('content')))
     progress=json.loads(notes[notes.index('{'):])['next_gallery_observation']
     assert progress['step']=='click_thumbnail' and progress['label']=='Blue triangle' and progress['thumbnail_selector']=='#blue',progress
     m={'role':'assistant','content':'Finished Orange; no more work needed.'}
     gallery_step+=1
    elif gallery_step < len(gallery_calls):
     action,args=gallery_calls[gallery_step]
     m={'role':'assistant','tool_calls':[{'id':'gallery'+str(len(packets)),'type':'function','function':{'name':'browser','arguments':json.dumps(dict(args,action=action))}}]}
     gallery_step+=1
    else:
     m={'role':'assistant','content':'No preview or closure was observed.'}
   body=json.dumps({'choices':[{'message':m,'finish_reason':'tool_calls' if m.get('tool_calls') else 'stop'}]}).encode()
   self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(body)));self.end_headers();self.wfile.write(body)
 server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Local);threading.Thread(target=server.serve_forever,daemon=True).start();site=f'http://127.0.0.1:{server.server_port}'
 browser=None;agent=None
 try:
  profile=root/'chrome';profile.mkdir()
  browser=subprocess.Popen([a.chromium,'--headless=new','--remote-debugging-address=127.0.0.1','--remote-debugging-port=0','--no-first-run','--no-default-browser-check','--user-data-dir='+str(profile),'about:blank'],stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
  deadline=time.monotonic()+20
  while not (profile/'DevToolsActivePort').exists():
   if browser.poll() is not None:raise RuntimeError('Chromium startup failed; no sandbox workaround attempted: '+browser.stderr.read().decode()[-1500:])
   if time.monotonic()>deadline:raise RuntimeError('Chromium startup deadline')
   time.sleep(.05)
  port=(profile/'DevToolsActivePort').read_text().splitlines()[0]
  env=fixture_env(root)
  agent=subprocess.Popen([str(binary),'--root',str(work),'--base-url',site+'/v1','--model','fixture','--no-stream','--no-rotation','chat'],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
  def wait_prompt(approve=False):
   text=b'';answered=0;end=time.monotonic()+40
   while time.monotonic()<end:
    if select.select([agent.stdout],[],[],.05)[0]:
     chunk=os.read(agent.stdout.fileno(),65536)
     if not chunk:break
     text+=chunk
    n=text.count(b'Approve this ONE action?')+text.count(b'Allow the requested operation and page reads for this task?')
    if n>answered:
     assert approve,'unexpected approval';agent.stdin.write((b'n\n' if approve=='deny' else b'y\n')*(n-answered));agent.stdin.flush();answered=n
    if b'blue-dragon> ' in text:return text.decode()
   raise AssertionError('CLI did not return to prompt: '+text.decode()[-3000:])
  wait_prompt()
  def send(text,approve=False):agent.stdin.write((text+'\n').encode());agent.stdin.flush();return wait_prompt(approve)
  send('/browser attach '+port)
  send('/scope allow '+site+'/ mutate')
  send('/browser do '+json.dumps({'action':'open','url':site+'/start'}),True)
  def browser_do(action, approve=False, **args):
   return send('/browser do '+json.dumps(dict(action=action,**args)),approve)
  def result(text):
   # The approval panel can echo the JSON arguments before the actual result.
   end=text.rsplit('blue-dragon> ',1)[0].rstrip()
   for start,char in enumerate(end):
    if char!='{':continue
    try: obj,used=json.JSONDecoder().raw_decode(end[start:])
    except ValueError:continue
    if start+used==len(end):return obj
   raise AssertionError('No terminal result object: '+end[-1200:])
  net=result(browser_do('network',True))
  same=result(browser_do('snapshot',compact=True))
  assert same['ok'] and same['result']['title']=='Before',same
  rows=net['result']['entries']
  row=next(r for r in rows if r['event']=='response' and r['url']==site+'/fixture.js')
  denied=result(browser_do('save_response','deny',request_id=row['request_id'],path='denied.js'))
  assert denied['denied'] is True and not (work/'denied.js').exists()
  capture_id=row['request_id']
  (work/'sample.js').write_text('/* stale file */')
  send('Save the observed local fixture script in capture/saved.js and read its first comment from disk.',True)
  capture_id=None
  assert read_done and (work/'capture/saved.js').read_bytes()==script
  denied_overwrite=browser_do('save_response',request_id=row['request_id'],path='capture/saved.js')
  assert 'Destination already exists' in denied_overwrite and (work/'capture/saved.js').read_bytes()==script
  assert gets.count('/fixture.js')==1,gets
  field=result(browser_do('fill',True,selector='#name',value='Cedar-72'))
  assert field['ok'] and field['result']['matched'],field
  click=result(browser_do('click',True,selector='#preview'))
  assert click['ok'] and click['result']['clicked'],click
  shown=result(browser_do('wait_for',True,selector='output',text='Cedar-72'))
  assert shown['ok'],shown
  browser_do('navigate',True,url=site+'/gallery')
  gallery_step=0
  gallery_answer=send('Test Orange circle first, then Blue triangle. For each thumbnail click it once, read its dialog preview, click Close and verify closure. Report one row per button.',True)
  gallery_step=None
  assert ' · match · ' in gallery_answer and ' · mismatch · ' in gallery_answer,gallery_answer
  assert gallery_answer.count('verified closed E')>=2 and 'No preview or closure was observed.' not in gallery_answer,gallery_answer
  assert result(browser_do('evaluate',True,expression='window.visits'))['result']==['orange','blue']
  assert result(browser_do('evaluate',True,expression="document.querySelector('dialog').open"))['result'] is False
  browser_do('navigate',True,url=site+'/start')
  answer=send('Follow the Next link on the local page, read the resulting URL, title and main heading, then report them and stop.',True)
  returned=result(browser_do('navigate',True,url=site+'/start'))
  assert returned['ok'],returned
  home=result(browser_do('snapshot',True,compact=True))
  assert home['ok'] and home['result']['url']==site+'/start' and home['result']['h1']==['Start'],home
  agent.stdin.write(b'/exit\n');agent.stdin.flush();agent.wait(timeout=5)
  s=json.loads(next((root/'state/sessions').glob('*.json')).read_text())
  read=next(o for o in s['observations'] if o['tool']=='read_file_window')
  window=json.loads(s['messages'][read['message_index']]['content'])
  assert window['path']=='capture/saved.js' and window['content'].encode()==script[:4096]
  saved_values=[json.loads(s['messages'][o['message_index']]['content']) for o in s['observations'] if o['tool']=='browser']
  saved=next(r for r in saved_values if r.get('saved_to_disk') and r.get('path')=='capture/saved.js')
  assert saved['sha256']==hashlib.sha256(script).hexdigest() and saved['complete_browser_body']
  assert saved['evidence_id']!=read['id'] and saved['request_id']==row['request_id']
  observations=[o for o in s['observations'] if o['tool']=='browser'];values=[json.loads(s['messages'][o['message_index']]['content']) for o in observations]
  calls=[c for m in s['messages'][s['user_turns'][-1]:] for c in m.get('tool_calls',[]) if c['function']['name']=='browser']
  assert sum(json.loads(c['function']['arguments'])['action']=='click' for c in calls)==1
  assert len(calls)==4,(calls,answer)
  last=values[-1];assert last['ok'] is True
  assert last['result']['url']==site+'/done' and last['result']['title']=='After' and last['result']['h1']==['Reached'],last
  assert last['result']['compact'] is True and len(last['result']['elements'])==1
  assert s['last_report']['finished'] is True and s['last_report']['task_status']!='needs_verification',s['last_report']
  print(json.dumps({'passed':True,'real_browser':'Chromium CDP','provider':'local scripted','browser_tool_calls':4,'clicks':1,'final_url_path':'/done','title':'After','h1':['Reached'],'recall_calls':0,'physical_phone':False,'gallery_clicks':['orange','blue'],'gallery_closures':2,'gallery_alias_replay_prevented':True,'preview_text':'Cedar-72','returned_heading':'Start','saved_browser_bytes':len(script),'asset_http_requests':gets.count('/fixture.js'),'denial_no_file':True,'overwrite_blocked':True}))
 finally:
  if agent and agent.poll() is None:agent.terminate();agent.wait(timeout=5)
  if browser and browser.poll() is None:browser.terminate();browser.wait(timeout=5)
  server.shutdown();server.server_close()

"""Native Codex approval regression with local mock Responses/MCP; no inference."""
import json, os, sys, subprocess, tempfile, pathlib, threading, time, queue
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
MCP = "import json,sys,pathlib\nfor line in sys.stdin:\n x=json.loads(line);method=x.get('method');i=x.get('id')\n if i is None:continue\n if method=='initialize':r={'protocolVersion':'2024-11-05','capabilities':{'tools':{}},'serverInfo':{'name':'forum-fixture','version':'1'}}\n elif method=='tools/list':r={'tools':[{'name':'post_reply','description':'Post a reply to the local test forum','inputSchema':{'type':'object','properties':{'body':{'type':'string'}},'required':['body'],'additionalProperties':False},'annotations':{'readOnlyHint':False,'destructiveHint':True,'openWorldHint':False}}]}\n elif method=='tools/call':\n  pathlib.Path(sys.argv[1]).write_text(json.dumps(x));r={'content':[{'type':'text','text':'Posted to local fixture.'}],'isError':False}\n else:r={}\n print(json.dumps({'jsonrpc':'2.0','id':i,'result':r}),flush=True)\n"

def run(approved):
    with tempfile.TemporaryDirectory(prefix='forum-native-') as d:
        root = pathlib.Path(d)
        (root / 'mcp.py').write_text(MCP)
        (root / 'workspace').mkdir()
        calls = []

        class Model(BaseHTTPRequestHandler):

            def log_message(self, *args):
                pass

            def do_POST(self):
                request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                calls.append(request)
                tools = request.get('tools', [])
                names = []

                def scan(x):
                    if isinstance(x, dict):
                        if 'name' in x:
                            names.append(x['name'])
                        for v in x.values():
                            scan(v)
                    elif isinstance(x, list):
                        for v in x:
                            scan(v)
                scan(tools)
                if len(calls) == 1:
                    matches = [n for n in names if 'post_reply' in n]
                    if not matches:
                        print('No forum tool found. Tool names:', names, flush=True)
                        item = {'id': 'msg_1', 'type': 'message', 'role': 'assistant', 'content': [{'type': 'output_text', 'text': 'No tool found', 'annotations': []}]}
                    else:
                        item = {'id': 'fc_1', 'type': 'function_call', 'call_id': 'call_1', 'name': matches[0], 'namespace': 'mcp__agentmanager_board', 'arguments': '{"body":"Local fixture reply"}'}
                else:
                    item = {'id': 'msg_2', 'type': 'message', 'role': 'assistant', 'content': [{'type': 'output_text', 'text': 'Finished local test.', 'annotations': []}]}
                response = {'id': 'resp_' + str(len(calls)), 'object': 'response', 'created_at': 1, 'status': 'completed', 'model': 'fixture-model', 'output': [item], 'usage': {'input_tokens': 1, 'output_tokens': 1, 'total_tokens': 2, 'input_tokens_details': {'cached_tokens': 0}, 'output_tokens_details': {'reasoning_tokens': 0}}}
                events = [{'type': 'response.created', 'response': {**response, 'status': 'in_progress', 'output': []}}, {'type': 'response.output_item.added', 'output_index': 0, 'item': item}, {'type': 'response.output_item.done', 'output_index': 0, 'item': item}, {'type': 'response.completed', 'response': response}]
                self.send_response(200)
                self.send_header('Content-Type', 'text/event-stream')
                self.end_headers()
                for e in events:
                    self.wfile.write(('event: ' + e['type'] + '\ndata: ' + json.dumps(e) + '\n\n').encode())
                self.wfile.flush()
        server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        config = f'model = "fixture-model"\nmodel_provider = "fixture"\napproval_policy = "on-request"\nsandbox_mode = "workspace-write"\n[model_providers.fixture]\nname = "Local no-inference fixture"\nbase_url = "http://127.0.0.1:{server.server_port}/v1"\nwire_api = "responses"\nrequires_openai_auth = false\n'
        (root / 'config.toml').write_text(config)
        env = os.environ.copy()
        env['CODEX_HOME'] = d
        p = subprocess.Popen(['codex', 'app-server', '--stdio'], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=(root / 'stderr').open('w'), text=True)
        events = []
        messages = queue.Queue()
        threading.Thread(target=lambda: [messages.put(line) for line in p.stdout], daemon=True).start()

        def send(x):
            p.stdin.write(json.dumps(x) + '\n')
            p.stdin.flush()

        def receive(timeout=30):
            try:
                line = messages.get(timeout=timeout)
            except queue.Empty:
                raise RuntimeError('Timeout: ' + (root / 'stderr').read_text()[-1500:])
            return json.loads(line)

        def call(i, method, params):
            send({'id': 'client-' + str(i), 'method': method, 'params': params})
            while True:
                x = receive()
                events.append(x)
                if x.get('id') == 'client-' + str(i):
                    if 'error' in x:
                        raise RuntimeError(x['error'])
                    return x['result']
        try:
            call(1, 'initialize', {'clientInfo': {'name': 'forum-native-test', 'version': '1'}, 'capabilities': {'experimentalApi': True}})
            send({'method': 'initialized'})
            config = {'mcp_servers': {'agentmanager_board': {'command': sys.executable, 'args': [str(root / 'mcp.py'), str(root / 'posted')], 'required': True}}}
            if approved:
                if len(sys.argv) > 1:
                    policy = json.loads(pathlib.Path(sys.argv[1]).read_text())
                    config['mcp_servers']['agentmanager_board'].update({k: v for k, v in policy['mcp_servers']['agentmanager_board'].items() if k in ('default_tools_approval_mode', 'tools')})
                else:
                    config['mcp_servers']['agentmanager_board']['default_tools_approval_mode'] = 'approve'
                    config['mcp_servers']['agentmanager_board']['tools'] = {'post_reply': {'approval_mode': 'approve'}}
            started = call(2, 'thread/start', {'cwd': str(root / 'workspace'), 'approvalPolicy': 'on-request', 'sandbox': 'workspace-write', 'model': 'fixture-model', 'config': config})
            thread = started['thread']['id']
            assert started['approvalPolicy'] == 'on-request'
            assert started['sandbox']['type'] == 'workspaceWrite'
            call(3, 'turn/start', {'threadId': thread, 'input': [{'type': 'text', 'text': 'Post a reply using the forum tool.'}]})
            deadline = time.monotonic() + 35
            approvals = []
            while time.monotonic() < deadline:
                x = receive()
                events.append(x)
                if 'method' in x and 'id' in x:
                    approvals.append(x)
                    break
                if x.get('method') == 'turn/completed':
                    break
            result = {'preapproved': approved, 'modelRequests': len(calls), 'posted': (root / 'posted').exists(), 'approvals': [{'method': x['method'], 'params': x['params']} for x in approvals]}
            print(json.dumps(result, indent=2), flush=True)
            if not approved and approvals:
                send({'id': approvals[0]['id'], 'result': {'action': 'accept', 'content': {}}})
                while receive().get('method') != 'turn/completed':
                    pass
                assert (root / 'posted').exists(), 'Accepting the identified forum approval must run the tool'
            if not calls or (approved and (not result['posted'] or approvals)) or (not approved and (result['posted'] or not approvals)):
                print('Forum tool execution did not match the expected approval behavior.')
                raise RuntimeError('Unexpected approval outcome')
        finally:
            p.terminate()
            p.wait(timeout=5)
            server.shutdown()
run(False)
run(True)

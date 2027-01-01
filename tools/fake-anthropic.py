#!/usr/bin/env python3
"""A stand-in for Anthropic's Messages API, for tests. Listens on 127.0.0.1:8399."""
import json,sys,http.server,time
class H(http.server.BaseHTTPRequestHandler):
    protocol_version="HTTP/1.1"
    def log_message(s,*a): pass
    def do_GET(s): s.out(b"{}")
    def do_HEAD(s): s.out(b"")
    def out(s,b,ct="application/json",code=200):
        s.send_response(code); s.send_header("content-type",ct); s.send_header("content-length",str(len(b))); s.end_headers(); s.wfile.write(b)
    def do_POST(s):
        body=json.loads(s.rfile.read(int(s.headers.get("content-length",0))) or b"{}")
        if "messages" not in s.path or "count_tokens" in s.path: return s.out(b'{"input_tokens":10}')
        msgs=body.get("messages",[]); last=msgs[-1] if msgs else {}
        c=last.get("content"); tr=isinstance(c,list) and any(b.get("type")=="tool_result" for b in c)
        txt=json.dumps(c)
        # "two-step" asks for a second command once the first has run.
        done=sum(b.get("type")=="tool_result" for m in msgs if isinstance(m.get("content"),list) for b in m["content"])
        if tr and done==1 and "two-step" in json.dumps(msgs): blocks=[("tool_use",{"id":"toolu_%d"%time.time_ns(),"name":"Bash","input":{"command":"touch made-by-agent-2.txt && echo hi","description":"Create a second file"}})]
        elif tr: blocks=[("text","The command ran. **Done.**")]
        elif "slow" in json.dumps(msgs) and body.get("tools"): blocks=[("text","word "*400)]
        elif body.get("tools"): blocks=[("text","I'll create the file, then check it."),("tool_use",{"id":"toolu_%d"%time.time_ns(),"name":"Bash","input":{"command":"touch made-by-agent.txt && echo hi","description":"Create a file"}})]
        else: blocks=[("text","ok")]
        stop="tool_use" if blocks[-1][0]=="tool_use" else "end_turn"
        u={"input_tokens":1200,"cache_read_input_tokens":800,"cache_creation_input_tokens":0,"output_tokens":42}
        if not body.get("stream"):
            cont=[{"type":"text","text":v} if t=="text" else {"type":"tool_use",**v} for t,v in blocks]
            return s.out(json.dumps({"id":"msg_1","type":"message","role":"assistant","model":body["model"],"content":cont,"stop_reason":stop,"stop_sequence":None,"usage":u}).encode())
        ev=[("message_start",{"message":{"id":"msg_%d"%time.time_ns(),"type":"message","role":"assistant","model":body["model"],"content":[],"stop_reason":None,"stop_sequence":None,"usage":{**u,"output_tokens":1}}})]
        for i,(t,v) in enumerate(blocks):
            if t=="text":
                ev.append(("content_block_start",{"index":i,"content_block":{"type":"text","text":""}}))
                for k in range(0,len(v),12): ev.append(("content_block_delta",{"index":i,"delta":{"type":"text_delta","text":v[k:k+12]}}))
            else:
                ev.append(("content_block_start",{"index":i,"content_block":{"type":"tool_use","id":v["id"],"name":v["name"],"input":{}}}))
                ev.append(("content_block_delta",{"index":i,"delta":{"type":"input_json_delta","partial_json":json.dumps(v["input"])}}))
            ev.append(("content_block_stop",{"index":i}))
        ev+= [("message_delta",{"delta":{"stop_reason":stop,"stop_sequence":None},"usage":u}),("message_stop",{})]
        s.send_response(200); s.send_header("content-type","text/event-stream"); s.send_header("connection","close"); s.end_headers()
        try:
            for n,d in ev:
                s.wfile.write(f"event: {n}\ndata: {json.dumps({'type':n,**d})}\n\n".encode()); s.wfile.flush()
                if "slow" in json.dumps(msgs): time.sleep(.05)
        except BrokenPipeError: pass
        s.close_connection=True
http.server.ThreadingHTTPServer(("127.0.0.1",8399),H).serve_forever()

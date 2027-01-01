"""No network or provider credentials. Pass a built pado executable, with Node on PATH."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ADAPTERS = """codex claude opencode agy pi hermes openclaw dsh raycast copilot cursor-agent
kiro-cli cline aider gemini goose qwen amp auggie crush kilo kimi droid openhands""".split()
FIXTURE = r'''
const fs=require("node:fs"), assert=require("node:assert/strict");
const name=require("node:path").basename(__filename, ".cjs"), args=process.argv.slice(2);
if(args[0]==="--help"){console.log("Options:\n  --test   "+name);process.exit(0)}
let text=fs.readFileSync(0,"utf8");
if(["dsh","copilot","cursor-agent","aider","gemini","qwen","auggie","droid","openhands"].includes(name)){
  assert.equal(text,"");
  text=args.pop();
  assert(text.startsWith("Pado task:\n"));
}
assert(!args.includes("--force")&&!args.includes("--yes")&&!args.includes("--yolo"));
if(name==="agy") text=JSON.parse(text).message.content;
assert(text.includes("SINGLE-GOAL-451"));
assert(text.includes("검사 & echo $HOME"));
if(process.env.PREVIOUS)assert(text.includes("received-"+process.env.PREVIOUS));
if(process.env.STOP){setTimeout(()=>{},30000)}
else{
 const reply="received-"+name;
 if(name==="agy")console.log(JSON.stringify({event:"result",result:{status:"SUCCESS",response:reply}}));
 else if(name==="opencode"){
   console.log(JSON.stringify({type:"text",part:{text:reply}}));
   console.log(JSON.stringify({type:"step_finish",part:{reason:"stop"}}));
 }else if(name==="cline"){
   console.log(JSON.stringify({type:"agent_event",text:"discard"}));
   console.log(JSON.stringify({type:"run_result",text:reply}));
 }else console.log(reply);
}
'''


def main(pado, root):
    env = os.environ.copy()
    for engine in ADAPTERS:
        stub = root / (engine + ".cjs")
        stub.write_text(FIXTURE, encoding="utf-8")
        env["PADO_AGENT_" + engine.upper().replace("-", "_")] = str(stub)
    subprocess.run(["git", "init", "-q"], cwd=root, check=True)

    def run(*args, ok=True, message=""):
        result = subprocess.run([pado, "control", *args], input=message.encode(), cwd=root,
                                env=env, capture_output=True, timeout=20)
        assert (result.returncode == 0) == ok, (args, result.stderr)
        return result.stdout.decode().strip()

    entries = {r["engine"]: r for r in json.loads(run("catalog"))}
    assert set(entries) == set(ADAPTERS)
    assert all(r["installed"] and r["managed"] for r in entries.values())
    goal = '--force SINGLE-GOAL-451\n검사 & echo $HOME'
    for i, name in enumerate(ADAPTERS):
        item = entries[name]
        matches = json.loads(run("commands", name))["matches"]
        assert matches and (name == "raycast" or name in matches[0])
        if item["requiresWrite"]:
            run("start", "blocked", "--engine", name, "test", ok=False)
        if not item["canWrite"]:
            run("start", "blocked", "--engine", name, "--write", "test", ok=False)
        access = ["--write"] if item["canWrite"] else []
        action = "start" if i == 0 else "switch"
        reply = run(action, "work", "--engine", name, *access, "-",
                    message=goal if not i else "Continue.")
        assert reply == "received-" + name, (name, reply)
        env["PREVIOUS"] = name
        assert run("resume", "work", "--engine", name, *access) == reply
        info, = json.loads(run("list"))
        assert info["engine"] == name and info["completed"] and not info["running"]
        packet = json.loads(run("compact", "work"))
        assert packet["goal"] == goal and len(packet["recent"]) <= 3
        assert packet["recent"][-1]["report"].strip() == reply
        print(name, "ok")
    run("resume", "work", "--engine", "pi", ok=False)
    run("verify", "work", "--engine", "aider", ok=False)
    run("commands", "../other", ok=False)
    run("switch", "work", "--engine", "unknown", ok=False)
    run("import", "copy", message=json.dumps(packet))
    run("import", "copy", ok=False, message=json.dumps(packet))
    assert not json.loads(run("compact", "copy"))["recent"][-1]["completed"]
    print("24 adapters, 48 turns, guardrails and transfer passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        main(Path(sys.argv[1]).resolve(), Path(directory))

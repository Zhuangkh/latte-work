#!/usr/bin/env python3
"""Deterministic Antigravity ACP peer. Only prompted sessions have durable state."""
import json
import os
from pathlib import Path
import sys
import uuid

if sys.argv[1:] == ["--version"]:
    print("1.5.27")
    sys.exit(0)
assert sys.argv[1:] == ["acp", "--stdio"]


def emit(**fields):
    print(json.dumps({"jsonrpc": "2.0", **fields}), flush=True)


def update(kind, **fields):
    emit(method="session/update", params={"sessionId": sid, "update": {"sessionUpdate": kind, **fields}})


def option(key, value, options):
    return {"id": key, "type": "select", "currentValue": value,
            "options": [{"name": v.title(), "value": v} for v in options]}


def config():
    return {"configOptions": [option("model", model, ["neon", "carbon"]),
                              option("thought_level", effort, ["low", "high"] if model == "neon" else ["medium", "max"])]}


def permission(rpc_id, tool_id):
    emit(id=rpc_id, method="session/request_permission", params={
        "sessionId": sid, "toolCall": {"toolCallId": tool_id},
        "options": [{"kind": k, "optionId": k + "-id"} for k in ("allow_always", "reject_once", "allow_once")],
    })


def stop(reason):
    emit(id=prompt_id, result={"stopReason": reason})


pending_replies = None
sid = None
model, effort, mode = "neon", "high", "default"
for line in sys.stdin:
    message = json.loads(line)
    method, params = message.get("method"), message.get("params", {})
    rid = message.get("id")
    if method == "initialize":
        assert params["protocolVersion"] == 1
        emit(id=rid, result={"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"resume": {}, "close": {}}}})
    elif method in ("session/new", "session/resume"):
        cwd = Path(params["cwd"])
        assert cwd.resolve() == Path.cwd() and params["mcpServers"] == []
        if (cwd / "login-required").exists():
            emit(id=rid, error={"code": -32000, "message": "credentials: private_fixture_value"})
            continue
        if method == "session/resume":
            sid = params["sessionId"]
            assert (cwd / sid).is_file()
            update("agent_message_chunk", content={"type": "text", "text": "old replay"})
        else:
            sid = "native-" + uuid.uuid4().hex
        modes = ["default", "plan", "auto"]
        if (cwd / "project-mode").exists():
            modes.append("project-mode")
        if os.environ.get("AGY_PROFILE") == "custom":
            modes.append("profile-mode")
        settings = {"modes": {"currentModeId": mode, "availableModes": [{"id": m, "name": m.title()} for m in modes]}, **config()}
        if os.environ.get("TEST_API_KEY"):
            settings["modes"]["availableModes"][0]["description"] = os.environ["TEST_API_KEY"]
        if (cwd / "log-probes").exists():
            with (cwd / "probes").open("a") as f:
                print("attach", file=f)
        commands = [{"name": "goal", "description": "Define a goal", "input": {"hint": "objective"}}]
        if (cwd / "catalog-marker").exists():
            marker = os.environ["TEST_API_KEY"]
            models = settings["configOptions"][0]
            models["currentValue"] = "model-" + marker
            models["options"][0]["name"] = "Label " + marker
            models["options"].append({"name": "hidden", "value": models["currentValue"]})
            settings["modes"]["availableModes"].append({"id": "mode-" + marker, "name": marker})
            commands[0].update(description="Description " + marker, input={"hint": "Hint " + marker})
            commands.append({"name": "cmd-" + marker})
        emit(id=rid, result={**settings, **({"sessionId": sid} if method == "session/new" else {})})
        update("available_commands_update", availableCommands=commands)
    elif method == "session/close":
        assert params["sessionId"] == sid
        emit(id=rid, result={})
    elif method == "session/set_config_option":
        assert params["sessionId"] == sid
        key, value = params["configId"], params["value"]
        if key == "model":
            assert value in ("carbon", "neon")
            if (cwd / "missing-model-confirmation").exists():
                emit(id=rid, result={})
                continue
            if not (cwd / "ignore-model").exists():
                model = value
        else:
            assert key == "thought_level" and value in [v["value"] for v in config()["configOptions"][1]["options"]]
            effort = value
        emit(id=rid, result=config())
    elif method == "session/set_mode":
        assert params["sessionId"] == sid
        mode = params["modeId"]
        assert mode in modes
        emit(id=rid, result={})
    elif method == "session/prompt":
        assert params["sessionId"] == sid
        prompt_id = rid
        prompt = params["prompt"][0]["text"]
        with (cwd / sid).open("a") as log:
            log.write(json.dumps([prompt, model, effort, mode]) + "\n")
        if prompt == "exit":
            sys.exit(2)
        if prompt == "overlap":
            for tool in ("a", "b"):
                if tool == "a":
                    update("tool_call", toolCallId=tool, title="Read", rawInput={"path": tool})
                else:
                    update("tool_call", toolCallId=tool, title="Bash", rawInput={"command": "list-fixtures"})
                    update("tool_call_update", toolCallId=tool, locations=[{"path": "fixture.txt"}])
                permission(tool, tool)
            update("tool_call_update", toolCallId="a", status="completed")
            permission("late", "a")
        elif prompt == "end-with-pending":
            pending_replies = {89, "pending"}
            for index, native_id in enumerate([89, "pending"]):
                tool = "pending-" + str(index)
                update("tool_call", toolCallId=tool, title="Read", rawInput={"path": tool})
                permission(native_id, tool)
            stop("end_turn")
        elif prompt == "check-native-replies":
            assert pending_replies == set()
            update("agent_message_chunk", content={"type": "text", "text": "native replies verified"})
            stop("end_turn")
        elif prompt in ("permission", "cancel", "cancel-error", "cancel-late", "cancel-silent", "deny-replay"):
            active_tool = "read-" + str(prompt_id)
            update("tool_call", toolCallId=active_tool, title="Read", rawInput={"path": "demo"})
            permission("p", active_tool)
            if prompt == "cancel-silent":
                (cwd / "silent-pid").write_text(str(os.getpid()))
        else:
            update("agent_message_chunk", content={"type": "text", "text": "reply "})
            update("agent_message_chunk", content={"type": "text", "text": prompt})
            stop("end_turn")
    elif method == "session/cancel":
        assert params["sessionId"] == sid
        if prompt == "cancel-error":
            emit(id=prompt_id, error={"code": -32603, "message": "private_fixture_value"})
        elif prompt != "cancel-silent":
            stop("end_turn" if prompt == "cancel-late" else "cancelled")
    elif method is None and prompt == "end-with-pending":
        assert message["result"]["outcome"] == {"outcome": "cancelled"}
        pending_replies.remove(rid)
    elif method is None and prompt == "overlap":
        outcome = message["result"]["outcome"]
        if rid in ("a", "late"):
            assert outcome == {"outcome": "cancelled"}
            (cwd / ("cancelled-" + rid)).touch()
        else:
            assert rid == "b" and outcome == {"outcome": "selected", "optionId": "allow_once-id"}
            assert all((cwd / ("cancelled-" + key)).exists() for key in ("a", "late"))
            stop("end_turn")
    elif method is None and rid == "p":
        outcome = message["result"]["outcome"]
        if prompt.startswith("cancel"):
            assert outcome == {"outcome": "cancelled"}
            continue
        if prompt == "deny-replay":
            if outcome.get("optionId") == "reject_once-id":
                permission("p", active_tool)
            else:
                assert outcome == {"outcome": "cancelled"}
                stop("end_turn")
            continue
        assert outcome["outcome"] == "selected"
        value = outcome["optionId"]
        assert value in ("allow_once-id", "reject_once-id")
        update("tool_call_update", toolCallId=active_tool, status="in_progress", rawOutput=value)
        update("tool_call_update", toolCallId=active_tool, status="completed" if value == "allow_once-id" else "failed")
        stop("end_turn")
    else:
        raise AssertionError(method)

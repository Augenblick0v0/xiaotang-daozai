"""共享会话联调。只生成固定测试事件，不执行命令、不读取工作区。"""
import argparse
import asyncio
import hmac
import json
from pathlib import Path
import time
from uuid import uuid4

from websockets.asyncio.server import serve
from websockets.exceptions import ConnectionClosed


class Fixture:
    def __init__(self, root, kind, waiting):
        self.root = root
        self.kind = kind
        self.thread_id = str(uuid4())
        self.turn_id = str(uuid4())
        self.item_id = str(uuid4())
        self.request_id = "daozai-fixture-1"
        self.clients = {}
        self.subscribed = set()
        self.replayed = set()
        self.started = int(time.time())
        self.waiting = waiting
        self.finished = False
        self.token = (root / "token").read_text(encoding="utf-8").strip()

    def authorize(self, connection, request):
        if request.path not in ("/", "/rpc") or not hmac.compare_digest(
            request.headers.get("Authorization", ""), f"Bearer {self.token}"
        ):
            return connection.respond(401, "Unauthorized\n")

    def thread(self, with_turns=False):
        status = {"type": "active", "activeFlags": ["waitingOnApproval" if self.kind == "approval" else "waitingOnUserInput"]} if self.waiting else {"type": "idle"}
        return {
            "id": self.thread_id, "sessionId": self.thread_id, "projectId": None,
            "name": "岛仔隔离联调", "preview": "仅供测试的合成会话", "ephemeral": False,
            "modelProvider": "openai", "model": "gpt-5.6-sol", "createdAt": self.started,
            "updatedAt": self.started, "cwd": str(self.root / "workspace"), "cliVersion": "0.150.0",
            "source": "vscode", "status": status, "turns": [self.turn()] if with_turns and (self.waiting or self.finished) else [],
        }

    def turn(self):
        return {"id": self.turn_id, "items": [self.command("completed" if self.finished else "inProgress")] if self.kind == "approval" else [], "status": "completed" if self.finished else "inProgress", "error": None, "startedAt": self.started}

    def command(self, status):
        return {"id": self.item_id, "type": "commandExecution", "command": "Write-Output daozai-fixture", "cwd": str(self.root / "workspace"), "processId": None, "source": "agent", "status": status, "commandActions": [], "aggregatedOutput": None, "exitCode": None, "durationMs": None}

    async def send(self, socket, value):
        try:
            await socket.send(json.dumps(value, ensure_ascii=False))
        except ConnectionClosed:
            pass

    async def notify(self, method, parameters):
        for socket in tuple(self.subscribed):
            await self.send(socket, {"method": method, "params": parameters})

    async def replay(self, socket):
        if not self.waiting or socket in self.replayed:
            return
        self.replayed.add(socket)
        scope = {"threadId": self.thread_id, "turnId": self.turn_id, "itemId": self.item_id}
        if self.kind == "approval":
            method = "item/commandExecution/requestApproval"
            scope.update({"startedAtMs": self.started * 1000, "command": "Write-Output daozai-fixture", "cwd": str(self.root / "workspace"), "reason": "隔离联调中的模拟确认", "availableDecisions": ["accept", "decline", "cancel"]})
        else:
            method = "item/tool/requestUserInput"
            scope["isBlocking"] = True
            scope["questions"] = [{"id": "fixture", "header": "隔离测试", "question": "请选择测试结果", "isOther": False, "isSecret": False, "options": [{"label": "保存样例", "description": "确认该合成测试选项"}, {"label": "跳过样例", "description": "无需处理"}]}]
        await self.send(socket, {"id": self.request_id, "method": method, "params": scope})
        self.log("replayed", client=self.clients[socket], method=method)

    def log(self, event, **fields):
        print(json.dumps({"event": event, **fields}, ensure_ascii=True), flush=True)

    def outcome(self, result):
        if self.kind == "approval":
            decision = result.get("decision")
            return decision if decision in ("accept", "decline", "cancel") else None
        answers = result.get("answers", {}).get("fixture", {}).get("answers", [])
        return answers[0] if answers in (["保存样例"], ["跳过样例"]) else None

    async def request(self, socket, method, params):
        if method == "initialize":
            client = params.get("clientInfo", {}).get("name", "unknown")
            self.clients[socket] = client
            return {"userAgent": "codex/0.150.0 daozai-test", "codexHome": str(self.root / "codex"), "platformFamily": "windows", "platformOs": "windows"}
        if method == "account/read":
            return {"account": {"type": "apiKey"}, "requiresOpenaiAuth": False, "userId": None}
        if method == "getAuthStatus":
            return {"authMethod": "apikey", "authToken": None, "requiresOpenaiAuth": False}
        if method == "account/rateLimits/read":
            return {"rateLimits": {}}
        if method == "thread/list":
            return {"data": [self.thread()], "nextCursor": None}
        if method == "thread/loaded/list":
            return {"data": [self.thread_id], "nextCursor": None}
        if method in ("thread/read", "thread/resume", "thread/start"):
            if params.get("threadId", self.thread_id) != self.thread_id:
                raise ValueError("Unknown fixture thread")
            reply = {"thread": self.thread(not params.get("excludeTurns", False))}
            if method != "thread/read":
                self.subscribed.add(socket)
                reply.update({
                    "approvalPolicy": "on-request", "approvalsReviewer": "user", "cwd": str(self.root / "workspace"),
                    "model": "gpt-5.6-sol", "modelProvider": "openai", "sandbox": {"type": "readOnly"},
                    "reasoningEffort": "medium", "serviceTier": None, "collaborationMode": None,
                    "disabledPluginIds": [], "instructionSources": [], "turnsBackwardsCursor": None,
                    "itemsBackwardsCursor": None,
                })
            return reply
        if method == "thread/turns/list":
            return {"data": [self.turn()] if self.waiting or self.finished else [], "nextCursor": None}
        if method == "thread/unsubscribe":
            self.subscribed.discard(socket)
            self.replayed.discard(socket)
            return {"status": "unsubscribed"}
        if method == "turn/start":
            if params.get("threadId") != self.thread_id or self.waiting or self.finished:
                raise ValueError("The test permits one turn per fixture")
            self.waiting = True
            self.subscribed.add(socket)
            return {"turn": self.turn()}
        if method == "model/list":
            return {"data": [{"id": "gpt-5.6-sol", "model": "gpt-5.6-sol", "displayName": "隔离测试模型", "description": "离线固定数据", "defaultReasoningEffort": "medium", "supportedReasoningEfforts": [{"reasoningEffort": "medium", "description": "测试"}], "hidden": False, "isDefault": True}], "nextCursor": None}
        if method == "config/read":
            return {"config": {"model": "gpt-5.6-sol", "approval_policy": "on-request"}, "origins": {}}
        if method == "configRequirements/read":
            return {"requirements": None}
        if method == "project/list":
            return {"data": [], "nextCursor": None}
        if method == "skills/list":
            return {"data": [{"cwd": str(self.root / "workspace"), "skills": [], "errors": []}]}
        if method == "marketplace/add":
            return {"marketplaceName": "daozai-fixture", "installedRoot": str(self.root / "codex"), "alreadyAdded": True}
        if method == "plugin/list":
            return {"marketplaces": [], "featuredPluginIds": [], "marketplaceLoadErrors": []}
        if method in ("app/list", "mcpServerStatus/list", "experimentalFeature/list"):
            return {"data": [], "nextCursor": None}
        return {}

    async def on_connection(self, socket):
        self.clients[socket] = "unknown"
        self.log("connected")
        try:
            async for raw in socket:
                message = json.loads(raw)
                method = message.get("method")
                identifier = message.get("id")
                if method is None:
                    if identifier == self.request_id and self.waiting and socket in self.replayed and "result" in message:
                        outcome = self.outcome(message["result"])
                        if outcome is None:
                            self.log("invalid-response", client=self.clients[socket], request=identifier)
                            continue
                        self.waiting = False
                        self.finished = True
                        self.log("resolved", client=self.clients[socket], thread=self.thread_id, request=identifier, turn=self.turn_id, outcome=outcome)
                        await self.notify("serverRequest/resolved", {"threadId": self.thread_id, "requestId": self.request_id})
                        if self.kind == "approval":
                            await self.notify("item/completed", {"threadId": self.thread_id, "turnId": self.turn_id, "item": self.command("completed"), "completedAtMs": int(time.time() * 1000)})
                        await self.notify("turn/completed", {"threadId": self.thread_id, "turn": self.turn()})
                    continue
                params = message.get("params") or {}
                fields = {"thread": params.get("threadId")} if method in ("thread/read", "thread/resume", "turn/start") else {}
                self.log("method", client=self.clients[socket], method=method, **fields)
                if identifier is None:
                    continue
                try:
                    output = await self.request(socket, method, params)
                except ValueError as error:
                    await self.send(socket, {"id": identifier, "error": {"code": -32602, "message": str(error)}})
                    continue
                await self.send(socket, {"id": identifier, "result": output})
                if method == "turn/start":
                    await self.notify("turn/started", {"threadId": self.thread_id, "turn": self.turn()})
                    if self.kind == "approval":
                        await self.notify("item/started", {"threadId": self.thread_id, "turnId": self.turn_id, "item": self.command("inProgress"), "startedAtMs": self.started * 1000})
                    for peer in tuple(self.subscribed):
                        await self.replay(peer)
                elif method in ("thread/resume", "thread/start"):
                    await self.replay(socket)
        finally:
            self.log("disconnected", client=self.clients.pop(socket))
            self.subscribed.discard(socket)
            self.replayed.discard(socket)


async def main(args):
    fixture = Fixture(args.root, args.kind, args.waiting)
    async with serve(fixture.on_connection, "127.0.0.1", 0, process_request=fixture.authorize) as server:
        port = server.sockets[0].getsockname()[1]
        ready = {"url": f"ws://127.0.0.1:{port}/rpc", "thread": fixture.thread_id, "turn": fixture.turn_id, "kind": args.kind}
        staging = args.root / "mock-ready.tmp"
        staging.write_text(json.dumps(ready), encoding="utf-8")
        staging.replace(args.root / "mock-ready.json")
        await asyncio.Future()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--kind", choices=("choice", "approval"), default="choice")
    parser.add_argument("--waiting", action="store_true")
    asyncio.run(main(parser.parse_args()))

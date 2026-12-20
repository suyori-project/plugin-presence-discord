"""Exercise a non-root production image with an isolated Discord IPC peer."""

import argparse
import json
import os
import queue
import re
import secrets
import socketserver
import struct
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

IMAGE = "localhost/suyori-presence-discord:conformance"
PROFILE = str(uuid.uuid4())
OTHER = str(uuid.uuid4())
APP = str(10**17 + secrets.randbelow(9 * 10**17))
USER = str(10**17 + secrets.randbelow(9 * 10**17))
WRONG_USER = str(int(USER) + 1)
TITLE = "Playback " + uuid.uuid4().hex
HEADER = struct.Struct("<II")


class Peer(socketserver.StreamRequestHandler):
    def handle(self):
        try:
            self.session()
        except (
            AssertionError,
            KeyError,
            OSError,
            TypeError,
            ValueError,
            struct.error,
        ) as error:
            self.server.errors.put(type(error).__name__)
        finally:
            self.server.closed.put(True)

    def send(self, opcode, value):
        body = json.dumps(value, separators=(",", ":")).encode()
        self.wfile.write(HEADER.pack(opcode, len(body)) + body)

    def session(self):
        self.connection.settimeout(140)
        ready = False
        while header := self.rfile.read(HEADER.size):
            opcode, length = HEADER.unpack(header)
            assert 0 < length < 4096
            body = json.loads(self.rfile.read(length))
            if not ready:
                assert opcode == 0 and body == {"client_id": APP, "v": 1}
                self.server.connections += 1
                account = self.server.user
                self.send(
                    1,
                    {
                        "cmd": "DISPATCH",
                        "evt": "READY",
                        "data": {"v": 1, "user": {"id": account}},
                    },
                )
                if account != USER:
                    assert not self.rfile.read(1)
                    return
                ready = True
                continue
            if opcode == 3:
                assert isinstance(body["nonce"], str)
                self.send(4, body)
                continue
            assert opcode == 1 and body["cmd"] == "SET_ACTIVITY"
            action = self.check_activity(body["args"])
            if self.server.disconnect:
                self.server.disconnect = False
                self.server.actions.append("close")
                self.send(2, {"code": 4000, "message": "IPC peer disconnected"})
                assert not self.rfile.read(1)
                return
            self.server.actions.append(action)
            self.send(
                1,
                {
                    "cmd": "SET_ACTIVITY",
                    "evt": None,
                    "nonce": body["nonce"],
                    "data": body["args"].get("activity"),
                },
            )
            if action == "cleared":
                assert not self.rfile.read(1)
                return

    @staticmethod
    def check_activity(args):
        assert args["pid"] > 0
        if "activity" not in args:
            assert list(args) == ["pid"]
            return "cleared"
        activity = args["activity"]
        assert activity["type"] == 3 and activity["details"] == TITLE
        assert set(activity) <= {"details", "type", "state", "assets", "timestamps"}
        assert all(
            marker not in str(activity) for marker in (PROFILE, OTHER, "internal-")
        )
        if activity["assets"]["small_image"] == "paused":
            assert "timestamps" not in activity
            return "paused"
        assert activity["assets"]["small_image"] == "playing"
        assert activity["timestamps"]["end"] - activity["timestamps"]["start"] == 600
        return "watching"


class Server(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True

    def __init__(self, path):
        super().__init__(str(path), Peer)
        self.user = WRONG_USER
        self.actions = []
        self.errors = queue.Queue()
        self.closed = queue.Queue()
        self.connections = 0
        self.disconnect = False

    def expect_disconnect(self, timeout=5):
        assert self.closed.get(timeout=timeout)
        assert self.errors.empty(), self.errors.get_nowait()


def update(paused=False, profile=PROFILE):
    return {
        "profileId": profile,
        "title": TITLE,
        "paused": paused,
        "durationSeconds": 600,
        "positionSeconds": 120,
        "watchTogetherRoomId": "internal-room",
        "media": {"domain": "MEDIA_DOMAIN_SHOW", "canonicalId": "internal-id"},
    }


class Container:
    def __init__(self, engine, directory):
        self.engine = engine
        self.directory = directory
        self.client = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def run(self, *args):
        return subprocess.check_output(
            [self.engine, *args], text=True, timeout=45
        ).strip()

    def __enter__(self):
        args = [
            "run",
            "--detach",
            "--rm",
            "--pull=never",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--publish",
            "127.0.0.1::8081",
            "--volume",
            f"{self.directory}:/run/peer:ro",
        ]
        # Only this user can open the dedicated test socket.
        if self.engine == "podman":
            args.append("--userns=keep-id:uid=65532,gid=65532")
        else:
            assert os.getuid() != 0
            args.extend(["--user", f"{os.getuid()}:{os.getgid()}"])
        for name, value in {
            "SUYORI_LISTEN_ADDR": "0.0.0.0:8081",
            "DISCORD_APPLICATION_ID": APP,
            "DISCORD_USER_ID": USER,
            "DISCORD_PROFILE_ID": PROFILE,
            "DISCORD_IPC_PATH": "/run/peer/discord-ipc-0",
            "DISCORD_PRESENCE_TIMEOUT_MS": "1200",
        }.items():
            args.extend(["--env", f"{name}={value}"])
        self.cid = self.run(*args, IMAGE)
        assert re.fullmatch("[a-f0-9]{64}", self.cid)
        return self

    def __exit__(self, *_):
        self.run("stop", "--time", "3", self.cid)

    def rpc(self, method, status=200, body=None):
        if method == "/healthz":
            path = method
        else:
            service = (
                "PluginService" if method == "HealthCheck" else "PresencePluginService"
            )
            path = f"/suyori.plugin.v1.{service}/{method}"
        req = urllib.request.Request(
            f"http://{self.addr}{path}",
            data=None if body is None else json.dumps(body).encode(),
            headers={
                "Content-Type": "application/json",
                "Connect-Protocol-Version": "1",
            },
        )
        try:
            response = self.client.open(req, timeout=4)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            assert response.status == status, (path, response.status, status)
            return json.loads(response.read(65536))

    def startup(self, status):
        self.addr = self.run("port", self.cid, "8081/tcp")
        assert re.fullmatch(r"127\.0\.0\.1:[0-9]+", self.addr)
        for _ in range(80):
            try:
                return self.rpc("/healthz", status)
            except (urllib.error.URLError, ConnectionError):
                time.sleep(0.1)
        raise RuntimeError("startup failed")


def verify(app, peer):
    rpc = app.rpc
    assert rpc("UpdatePresence", 403, update())["code"] == "permission_denied"
    peer.expect_disconnect()
    assert not peer.actions
    peer.user = USER
    assert rpc("/healthz")["state"] == "healthy"
    assert rpc("HealthCheck", 200, {})["state"] == "HEALTH_STATE_HEALTHY"
    caps = rpc("GetPresenceCapabilities", 200, {})["capabilities"]
    assert caps["supportsPlaybackProgress"] and caps["boundProfileId"] == PROFILE
    assert USER not in str(caps)
    assert (
        rpc("UpdatePresence", 403, update(profile=OTHER))["code"] == "permission_denied"
    )
    assert (
        rpc("ClearPresence", 403, {"profileId": OTHER})["code"] == "permission_denied"
    )
    print("Wrong account, profile and cross-profile clear rejected before publication")

    peer.disconnect = True
    assert rpc("UpdatePresence", 503, update())["code"] == "unavailable"
    peer.expect_disconnect()
    assert rpc("/healthz")["state"] == "healthy"
    assert peer.actions == ["close"]
    rpc("UpdatePresence", 200, update())
    rpc("UpdatePresence", 200, update())
    rpc("UpdatePresence", 200, update(True))
    rpc("ClearPresence", 200, {"profileId": PROFILE})
    peer.expect_disconnect()
    assert peer.actions == ["close", "watching", "paused", "cleared"]
    assert peer.connections == 3
    print(
        "CLOSE failed closed, fresh READY, watch, heartbeat, pause, clear and EOF passed"
    )

    rpc("UpdatePresence", 200, update())
    app.run("restart", "--time", "3", app.cid)
    peer.expect_disconnect()
    assert app.startup(200)["state"] == "healthy"
    assert peer.actions[-1] == "watching"
    assert len(peer.actions) == 5
    print(
        "Restart closed the socket and rechecked the account without replaying playback"
    )

    start = time.monotonic()
    rpc("UpdatePresence", 200, update())
    peer.expect_disconnect(timeout=135)
    assert time.monotonic() - start >= 119
    assert peer.actions[-2:] == ["watching", "cleared"]
    assert peer.connections == 5
    logs = app.run("logs", app.cid)
    assert all(
        value not in logs
        for value in (APP, USER, PROFILE, OTHER, TITLE, "internal-room")
    )
    print("120-second expiry, clear ACK, EOF and log redaction passed")


def main():
    if not __debug__:
        raise RuntimeError("This test requires Python assertions")
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", choices=("docker", "podman"), default="docker")
    args = parser.parse_args()
    with (
        tempfile.TemporaryDirectory(prefix="discord-peer-") as directory,
        Container(args.engine, directory) as app,
    ):
        assert app.startup(503)["state"] == "unhealthy"
        assert app.rpc("UpdatePresence", 503, update())["code"] == "unavailable"
        print("Missing IPC returned 503 for health and publication")
        with Server(Path(directory) / "discord-ipc-0") as peer:
            worker = threading.Thread(target=peer.serve_forever, daemon=True)
            worker.start()
            try:
                verify(app, peer)
            finally:
                peer.shutdown()
                worker.join(timeout=2)


if __name__ == "__main__":
    main()

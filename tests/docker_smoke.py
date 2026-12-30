"""Black-box checks of the Docker image. Needs Docker and only the standard library.

    docker build --tag ferrumdb:dev .
    python -B tests/docker_smoke.py --image ferrumdb:dev

Containers and the volume have unique names and are removed at the end. Ports
are published on 127.0.0.1 only. The image itself is kept.
"""

import argparse
import json
import subprocess
import tarfile
import time
import uuid
from pathlib import Path

from redis_differential import Client

ROOT = Path(__file__).resolve().parents[1]
NAME = f"ferrumdb-smoke-{uuid.uuid4().hex[:8]}"
HARDENED = ("--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges:true")


def docker(*arguments, check=True):
    done = subprocess.run(["docker", *arguments], capture_output=True, text=True, encoding="utf-8", timeout=120)
    if check and done.returncode:
        raise RuntimeError(f"docker {' '.join(arguments)}: {done.stderr.strip()}")
    return done.stdout + (done.stderr if arguments[0] == "logs" else "")


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def start(image, *flags, options=()):
    docker("run", "--detach", "--name", NAME, "--publish", "127.0.0.1::6380", *HARDENED, *options, image, *flags)


def wait_healthy():
    deadline = time.monotonic() + 60
    while (status := docker("inspect", "--format", "{{.State.Health.Status}}", NAME).strip()) != "healthy":
        require(time.monotonic() < deadline, f"health is {status}: {docker('logs', NAME)}")
        time.sleep(0.25)


def command(*arguments):
    """One command on a new connection, retried while the server starts."""
    deadline = time.monotonic() + 20
    while True:
        try:
            address = docker("port", NAME, "6380/tcp").split()[0]
            require(address.startswith("127.0.0.1:"), f"published on {address}")
            client = Client(int(address.rsplit(":", 1)[1]))
            reply = client.command(*arguments)
            client.close()
            if reply is not None:
                return reply
        except OSError:
            pass
        require(time.monotonic() < deadline, f"no reply: {docker('logs', NAME)}")
        time.sleep(0.1)


def stop(signal="TERM"):
    began = time.monotonic()
    docker("kill", "--signal", signal, NAME)
    status = docker("wait", NAME).strip()
    elapsed, logs = time.monotonic() - began, docker("logs", NAME)
    require(status == "0" and "Shutdown graceful" in logs, f"SIG{signal}: exit {status}: {logs}")
    require(elapsed < 8, f"SIG{signal} took {elapsed:.1f} s")
    return elapsed


def remove():
    docker("rm", "--force", NAME, check=False)


def contents(image):
    """Configuration and files: no root, shell, sources, toolchain or credentials."""
    config = json.loads(docker("image", "inspect", image))[0]
    settings = config["Config"]
    require(settings["User"] == "65532:65532", f"runs as {settings['User']!r}")
    require(set(settings["Volumes"]) == {"/data"} and set(settings["ExposedPorts"]) == {"6380/tcp"}, "volume or port")
    names = {entry.split("=", 1)[0] for entry in settings["Env"]}
    require(names <= {"PATH", "SSL_CERT_FILE"}, f"unexpected environment: {names}")
    docker("create", "--name", NAME, image)
    export = subprocess.Popen(["docker", "export", NAME], stdout=subprocess.PIPE)
    with tarfile.open(fileobj=export.stdout, mode="r|") as archive:
        files = [member.name for member in archive if member.isfile()]
    require(export.wait(timeout=60) == 0, "docker export failed")
    remove()
    forbidden = [f for f in files if f.endswith((".rs", ".toml", ".lock", ".aof", ".snap", ".env", "/sh", "/bash"))
                 or f.startswith(("build/", "root/", "data/")) or "cargo" in f or ".git/" in f]
    require(not forbidden, f"unexpected files: {forbidden[:5]}")
    require("usr/local/bin/ferrumdb" in files, "no executable")
    return f"user 65532, {len(files)} files, {config['Size'] / 1e6:.1f} MB as reported by Docker"


def health(image):
    start(image)
    wait_healthy()
    require(command("PING") == b"+PONG\r\n", "PING")
    ok = subprocess.run(["docker", "exec", NAME, "ferrumdb", "--health-check", "127.0.0.1:6380"], timeout=30)
    bad = subprocess.run(["docker", "exec", NAME, "ferrumdb", "--health-check", "127.0.0.1:1"],
                         timeout=30, capture_output=True)
    require((ok.returncode, bad.returncode) == (0, 1), f"health exits {ok.returncode}, {bad.returncode}")
    require("no authentication or TLS" in docker("logs", NAME).replace("\n", " "), "no exposure warning")
    remove()
    return "healthy, and a wrong port reports unhealthy"


def signals(image):
    times = []
    for signal in ("TERM", "INT", "HUP"):
        start(image)
        command("PING")
        times.append(f"SIG{signal} {stop(signal):.2f} s")
        remove()
    return "graceful exit 0: " + ", ".join(times)


def persistence(image):
    """Data written through a named volume survives docker stop and a new container."""
    options = ("--volume", f"{NAME}:/data")
    # Only a graceful stop syncs the journal with this policy.
    flags = ("--appendonly", "yes", "--aof-file", "smoke.aof", "--appendfsync", "no")
    start(image, *flags, options=options)
    for i in range(100):
        require(command("SET", f"k{i}", f"v{i}") == b"+OK\r\n", "SET")
    docker("stop", NAME)
    state = json.loads(docker("inspect", NAME))[0]["State"]
    require(state["ExitCode"] == 0 and not state["OOMKilled"], f"docker stop: {state}")
    require("Shutdown graceful" in docker("logs", NAME), "docker stop was not graceful")
    remove()
    start(image, *flags, options=options)
    require(command("DBSIZE") == b":100\r\n", "keys lost")
    require(command("GET", "k99") == b"$3\r\nv99\r\n", "value lost")
    stop()
    remove()
    return "100 keys survived docker stop and a new container"


def cache(image):
    start(image, "--maxmemory", "10000", "--maxmemory-policy", "allkeys-lru")
    for i in range(30):
        require(command("SET", f"k{i}", "x" * 1000) == b"+OK\r\n", "SET")
    size = int(command("DBSIZE")[1:])
    require(5 <= size < 10, f"{size} keys in a 10,000-byte budget")
    remove()
    return f"30 writes of 1,000 bytes left {size} keys in a 10,000-byte budget"


def compose(_):
    listed = docker("compose", "--file", str(ROOT / "compose.yaml"), "--profile", "*", "config", "--format", "json")
    services = json.loads(listed)["services"]
    require(set(services) == {"memory", "persistent", "cache"}, f"services {set(services)}")
    for name, service in services.items():
        for port in service["ports"]:
            require(port.get("host_ip") == "127.0.0.1", f"{name} is published on every interface")
    return "three valid services, all published on 127.0.0.1"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", default="ferrumdb:dev")
    image = parser.parse_args().image
    try:
        for check in (contents, health, signals, persistence, cache, compose):
            print(f"{check.__name__:12} {check(image)}", flush=True)
    finally:
        remove()
        docker("volume", "rm", NAME, check=False)
    print("All Docker checks passed.")


if __name__ == "__main__":
    main()

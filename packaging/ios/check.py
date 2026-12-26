#!/usr/bin/env python3
"""Drives a running development build of the iOS app over its automation channel and checks it.

The app must be built with the `control` feature and launched with `--control=PORT` and
EFFECTCRAFT_CONTROL_TOKEN set (see README.md); PORT must reach the app from this Mac: directly for
a simulator, through `iproxy PORT:PORT` for a device. Uses only its own small composition, in a new
project, and files in the app's Documents/Exports folder.

Usage: EFFECTCRAFT_CONTROL_TOKEN=… python3 packaging/ios/check.py PORT [--screenshot PATH] [--play SECONDS]
"""
import argparse
import json
import os
import socket
import statistics
import sys
import time


class App:
    def __init__(self, port):
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        self.sock.settimeout(90)
        self.lines = self.sock.makefile("rb")
        self.request("auth", token=os.environ["EFFECTCRAFT_CONTROL_TOKEN"])

    def request(self, method, **params):
        self.sock.sendall((json.dumps({"id": 1, "method": method, "params": params}) + "\n").encode())
        line = self.lines.readline()
        if not line:
            raise ConnectionError(f"{method}: the app closed the connection")
        reply = json.loads(line)
        if not reply.get("ok"):
            raise RuntimeError(f"{method} {params}: {reply.get('error', reply)}")
        return reply.get("result")

    def run(self, command, **params):
        return self.request("engine.execute", command=command, params=params)

    def rect(self, element):
        found = [e["rect"] for e in self.request("ui.elements", prefix=element) if e["id"] == element]
        if not found:
            raise RuntimeError(f"no element {element}")
        x, y, w, h = found[0]
        return x, y, x + w, y + h


def connect(port):
    """The app, once its interface answers (the first launch compiles its Metal pipelines)."""
    until = time.monotonic() + 60
    while True:
        try:
            app = App(port)
            app.request("ui.inspect")
            return app
        except (OSError, RuntimeError):
            if time.monotonic() > until:
                raise
            time.sleep(0.5)


def wait(what, check, seconds=20):
    until = time.monotonic() + seconds
    while not (value := check()):
        if time.monotonic() > until:
            raise RuntimeError(f"timed out: {what}")
        time.sleep(0.1)
    return value


def inside(inner, outer):
    return inner[0] >= outer[0] - 0.5 and inner[1] >= outer[1] - 0.5 and inner[2] <= outer[2] + 0.5 and inner[3] <= outer[3] + 0.5


def layers(app):
    comps = [i for i in app.run("project.summary")["items"] if i.get("type") == "Composition"]
    return comps[0]["layers"] if comps else 0


def check_graphics(app):
    gpu = app.request("ui.inspect")["gpuPreview"]
    assert gpu["adapter"], f"no GPU: {gpu}"
    return str(gpu["adapter"])


def check_layout(app):
    bars, editor = app.rect("ios.layout.bars"), app.rect("ios.layout.editor")
    assert inside(bars, editor), (bars, editor)
    for element in ("menu.File", "menu.Help"):
        assert inside(app.rect(element), bars), element
    for panel in ("panel.Timeline", "panel.Composition", "panel.Preview"):
        assert inside(app.rect(panel), editor), panel
    return f"bars {[round(v) for v in bars]}, editor {[round(v) for v in editor]}"


def check_shortcuts(app):
    if app.request("ui.inspect")["dialog"] == "Recovery":  # the last run was ended with unsaved work
        app.request("ui.key", key="Escape")
        wait("the recovery offer to close", lambda: not app.request("ui.inspect")["dialog"])
    app.run("file.newProject")
    app.run("comp.new", name="iOS check", width=640, height=360, duration=2, frameRate=24)
    app.run("layer.newSolid", color="#3080ff")
    app.run("layer.newSolid", color="#ff8030")
    count = layers(app)
    app.request("ui.key", key="Ctrl+Z")
    time.sleep(0.5)
    assert layers(app) == count, "Control+Z must not undo"
    app.request("ui.key", key="Cmd+Z")
    wait("Command+Z", lambda: layers(app) == count - 1)
    app.request("ui.key", key="Cmd+Shift+Z")
    wait("Shift+Command+Z", lambda: layers(app) == count)
    return "Command undoes and redoes, Control doesn't"


def folder(app):
    value = app.run("prefs.get", key="export.defaultOutputFolder")
    return value["value"] if isinstance(value, dict) else value


def check_save(app):
    path = f"{folder(app)}/check-{time.time_ns()}.ecproj"
    count = layers(app)
    app.run("file.saveAs", path=path)
    app.run("file.newProject")
    assert layers(app) == 0
    app.run("file.open", path=path)
    assert layers(app) == count, "the reopened project lost layers"
    try:
        app.run("file.saveAs", path="/System/check.ecproj")
    except RuntimeError as e:
        return f"reopened with {count} layers; an unwritable place gives: {str(e)[-90:]}"
    raise AssertionError("saving outside the sandbox reported success")


def check_export(app):
    out = f"{folder(app)}/check-{time.time_ns()}"
    app.run("comp.saveFrameAs", path=out + ".png")
    app.run("renderQueue.add", format="h264", output=out + ".mp4", timeSpan="custom", start=0.0, end=1.0, audio="off")
    app.run("renderQueue.render", wait=True)
    # Read back by the app itself: decodes the picture and counts the movie's frames.
    app.run("file.import", paths=[out + ".png", out + ".mp4"])
    items = {i["name"]: i for i in app.run("project.summary")["items"]}
    movie = next(i for n, i in items.items() if n.endswith(".mp4"))
    still = next(i for n, i in items.items() if n.endswith(".png"))
    assert still["size"] == [640, 360] and movie["size"] == [640, 360], (still, movie)
    assert abs(movie["duration"] - 1.0) < 0.05, movie
    return f"PNG {still['size']}, H.264 {movie['size']}, {movie['duration']} s"


def memory(app):
    """What the process and each cache hold, from the System Compatibility Report."""
    report = app.run("help.systemReport", quiet=True)
    mb = lambda n: f"{n / 2**20:.0f} MB"  # noqa: E731
    held = ", ".join(f"{h['holder']} {mb(h['bytes'])}" for h in report["caches"]["holders"])
    process = report["process"] or {}
    return f"process {mb(process.get('residentBytes', 0))}, budget {report['caches']['budget']}, caches: {held}, {report['os']}, {report['gpu']}"


def play(app, seconds, width, height, fps):
    """Plays a moving composition and measures how often the picture's frame changes.

    Sampled over the channel, so an interval is only as exact as the sampling (reported)."""
    app.run("file.newProject")
    app.run("comp.new", name=f"Play {height}p{fps}", width=width, height=height, duration=4, frameRate=fps)
    for n in range(4):
        app.run("layer.newSolid", color=("#3080ff", "#ff8030", "#30c060", "#c03090")[n], width=width // 3, height=height // 3)
        layer = "#1"
        app.run("prop.addKey", layer=layer, path="transform/position", time=0.0, value=[width * (n + 1) / 5, height * 0.2])
        app.run("prop.addKey", layer=layer, path="transform/position", time=3.9, value=[width * (4 - n) / 5, height * 0.8])
    app.request("ui.playback", action="play")
    changes, samples, last, start = [], 0, None, time.monotonic()
    while (now := time.monotonic()) - start < seconds:
        status = app.request("ui.playback", action="status")
        samples += 1
        frame = round(status["time"] * fps)
        if frame != last:
            changes.append(now)
            last = frame
    app.request("ui.playback", action="stop")
    steps = [(b - a) * 1000 for a, b in zip(changes, changes[1:])]
    if len(steps) < 2:
        return f"{height}p{fps}: {len(steps)} frame changes in {seconds} s"
    p95 = statistics.quantiles(steps, n=20)[-1]
    rate = len(steps) / (changes[-1] - changes[0])
    return (f"{height}p{fps}: {rate:.1f} frames/s over {seconds} s, interval median {statistics.median(steps):.0f} ms, "
            f"P95 {p95:.0f} ms, sampled every {seconds * 1000 / samples:.0f} ms")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("port", type=int)
    parser.add_argument("--screenshot", help="save the editor's picture in the app's Exports folder under this name")
    parser.add_argument("--play", type=float, metavar="SECONDS", help="also measure playback at 1080p, 12 and 24 fps")
    args = parser.parse_args()
    app = connect(args.port)
    failed = 0
    for check in (check_graphics, check_layout, check_shortcuts, check_save, check_export):
        try:
            print("ok    ", check.__name__[6:], "-", check(app), flush=True)
        except Exception as e:  # noqa: BLE001 (each check is reported, then the next one runs)
            failed += 1
            print("FAILED", check.__name__[6:], "-", repr(e), flush=True)
    if args.play:
        for fps in (12, 24):
            print("play  ", play(app, args.play, 1920, 1080, fps), flush=True)
        print("memory", memory(app), flush=True)
    if args.screenshot:
        print("shot  ", app.request("ui.screenshot", path=f"{folder(app)}/{args.screenshot}"))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

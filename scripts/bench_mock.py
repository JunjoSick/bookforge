"""Measure mock translations in an isolated workspace after building the CLI."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def fixture(path):
    paragraphs = "".join(
        f"<p>At the end of day {n}, the travelers crossed the quiet valley "
        "and rested on the far side of the river.</p>" for n in range(1, 25)
    )
    files = {
        "mimetype": "application/epub+zip",
        "META-INF/container.xml": """<container version="1.0"
           xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles>
           <rootfile full-path="package.opf" media-type="application/oebps-package+xml"/>
           </rootfiles></container>""",
        "package.opf": """<package xmlns="http://www.idpf.org/2007/opf"
           version="3.0" unique-identifier="id">
           <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
           <dc:identifier id="id">urn:bookforge:mock-benchmark</dc:identifier>
           <dc:title>Travelers</dc:title><dc:language>en</dc:language>
           <meta property="dcterms:modified">2026-01-01T00:00:00Z</meta></metadata>
           <manifest><item id="c" href="c.xhtml" media-type="application/xhtml+xml"/>
           <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
           </manifest><spine><itemref idref="c"/></spine></package>""",
        "nav.xhtml": """<html xmlns="http://www.w3.org/1999/xhtml"
           xmlns:epub="http://www.idpf.org/2007/ops"><head><title>Contents</title></head>
           <body><nav epub:type="toc"><ol><li><a href="c.xhtml">Journey</a></li></ol></nav></body></html>""",
        "c.xhtml": f"""<html xmlns="http://www.w3.org/1999/xhtml">
           <head><title>Journey</title></head><body>{paragraphs}</body></html>""",
    }
    with zipfile.ZipFile(path, "w") as archive:
        for name, text in files.items():
            archive.writestr(zipfile.ZipInfo(name), text.encode())


def command(binary, source, name):
    return [binary, "translate", source, "--source", "English", "--target", "Italian",
            "--provider", "mock", "--model", "mock-prefix-target", "--profile", "v1-fast",
            "--context-window", "0", "--concurrency", "1", "--batch-max-items", "1",
            "--max-segment-tokens", "64", "--ui", "quiet",
            "--progress-jsonl", f"{name}.jsonl", "--out", f"{name}.epub"]


def measure(directory, name, args):
    start = time.perf_counter_ns()
    subprocess.run(args, cwd=directory, check=True, stdout=subprocess.DEVNULL)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    report = json.loads((directory / f"{name}.report.json").read_bytes())
    perf = report.get("performance") or {}
    return dict(case=name, elapsed_ms=round(elapsed, 3), segments=report["total_segments"],
                cache_hits=report["cached_segments"],
                requests=perf.get("request_count", 0), p50_ms=perf.get("p50_latency_ms"),
                p95_ms=perf.get("p95_latency_ms"))


def interrupted(binary, source, directory):
    directory.mkdir()
    gate = directory / "release"
    events = directory / "resume.jsonl"
    process = subprocess.Popen(command(binary, source, "resume"), cwd=directory,
                               env=dict(os.environ, BOOKFORGE_MOCK_RELEASE_FILE=str(gate)),
                               stdout=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 30
        while process.poll() is None and time.monotonic() < deadline:
            lines = events.read_bytes().splitlines() if events.exists() else []
            if any(b'"RequestStarted"' in line for line in lines):
                job = next(json.loads(line)["JobCreated"]["job_id"]
                           for line in lines if b'"JobCreated"' in line)
                break
            time.sleep(0.02)
        else:
            raise RuntimeError("no mock request started for the resume benchmark")
        subprocess.run([binary, "stop", job], cwd=directory, check=True, timeout=15,
                       stdout=subprocess.DEVNULL)
        gate.touch()
        if process.wait(timeout=30) or (directory / "resume.epub").exists():
            raise RuntimeError("expected a stopped job without a published book")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
    return measure(directory, "resume", [binary, "resume", job, "--ui", "quiet"])


def export(source, variable):
    if os.environ.get(variable):
        destination = Path(os.environ[variable])
        with source.open("rb") as reader, destination.open("xb") as writer:
            shutil.copyfileobj(reader, writer)


def main():
    def output(*args):
        return subprocess.check_output(args, cwd=ROOT, text=True).strip()

    target = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1",
                               "--no-deps"))["target_directory"]
    binary = Path(target) / "release" / ("bookforge.exe" if os.name == "nt" else "bookforge")
    work = Path(tempfile.mkdtemp(prefix="bookforge-bench-")).resolve()
    print(f"Evidence in {work}", flush=True)
    # Do not inherit gates or latency injected by the lifecycle test suite.
    for key in ("BOOKFORGE_MOCK_RELEASE_FILE", "BOOKFORGE_MOCK_DELAY_MS"):
        os.environ.pop(key, None)
    source = work / "input.epub"
    if os.environ.get("BOOKFORGE_BENCH_INPUT"):
        shutil.copyfile(os.environ["BOOKFORGE_BENCH_INPUT"], source)
    else:
        fixture(source)
    metadata = dict(commit=output("git", "rev-parse", "HEAD"), rustc=output("rustc", "--version"),
                    profile="v1-fast", build="release", sha256=hashlib.sha256(source.read_bytes()).hexdigest())
    results = [measure(work, name, command(binary, source, name)) for name in ("cold", "warm")]
    results.append(interrupted(binary, source, work / "restart"))
    cold, warm, resumed = results
    if not os.environ.get("BOOKFORGE_BENCH_INPUT"):
        if (cold["cache_hits"] or not cold["requests"] or warm["requests"]
                or warm["cache_hits"] != cold["segments"]
                or not 0 < resumed["requests"] < cold["requests"]):
            raise RuntimeError(f"unexpected benchmark workload: {results}")
    summary = json.dumps(dict(metadata=metadata, runs=results), indent=2)
    (work / "benchmark.json").write_text(summary + "\n", encoding="utf-8")
    print(summary)
    export(work / "cold.epub", "BOOKFORGE_BENCH_OUTPUT")
    export(work / "cold.jsonl", "BOOKFORGE_BENCH_EVENTS")


if __name__ == "__main__":
    main()

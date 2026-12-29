"""TEMPORARY: runs tests again and again until one gets stuck, then says where its threads are."""
import os, subprocess, sys, tempfile, time
exe, mode, minutes = os.path.abspath(sys.argv[1]), sys.argv[2], float(sys.argv[3])
end = time.time() + minutes * 60
os.chdir("crates/captare-media")
win = os.name == "nt"
env = dict(os.environ, H_HOLD="1200")
if mode == "seeks4": cmds, limit = [["--exact", "decode::tests::hammer_seeks", "--nocapture"]], 420; env.update(H_THREADS="4", H_SECS="300")
elif mode == "seeks16": cmds, limit = [["--exact", "decode::tests::hammer_seeks", "--nocapture"]], 420; env.update(H_THREADS="16", H_SECS="300")
elif mode == "group": cmds, limit = [["--exact", "decode::tests::every_place_in_an_open_group_is_found"]] * 4, 500
elif mode == "damaged": cmds, limit = [["--exact", "decode::tests::damaged_video_files_are_harmless"]] * 4, 700
elif mode == "decode": cmds, limit = [["decode::tests", "--skip", "hammer"]], 900
elif mode == "first": cmds, limit = [["--exact", "decode::tests::every_place_in_an_open_group_is_found"]] * 4, 500; env["H_FLUSH_FIRST"] = "1"
elif mode == "free": cmds, limit = [["--exact", "decode::tests::every_place_in_an_open_group_is_found"]] * 4, 500; env["H_FREE"] = "1"
else: cmds, limit = [["--skip", "hammer"]], 1800

def stacks(pid):
    print("== STACKS of", pid, flush=True)
    if win:
        cdb = r"C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe"
        cmd = [cdb, "-pv", "-p", str(pid), "-y", os.path.dirname(exe) + r";srv*C:\sym*https://msdl.microsoft.com/download/symbols", "-lines", "-c", "!runaway 7;~*kc 60;~*kn 40;q"]
    else:
        env["DEBUGINFOD_URLS"] = "https://debuginfod.ubuntu.com"
        cmd = ["sudo", "-E", "gdb", "-p", str(pid), "-batch", "-ex", "set debuginfod enabled on", "-ex", "info threads", "-ex", "thread apply all bt 60"]
    try: print(subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=900).stdout.decode("utf-8", "replace"), flush=True)
    except Exception as e: print("no stacks:", e)

def core(pid):
    subprocess.run(["sudo", "chmod", "a+r", f"/tmp/core.{pid}"])
    e = dict(env, DEBUGINFOD_URLS="https://debuginfod.ubuntu.com")
    try: print("== CRASH of", pid, subprocess.run(["gdb", exe, f"/tmp/core.{pid}", "-batch", "-ex", "set debuginfod enabled on", "-ex", "bt 40", "-ex", "thread apply all bt 25"], env=e, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=600).stdout.decode("utf-8", "replace"), flush=True)
    except Exception as e: print("no core:", e)
    subprocess.run(["sudo", "rm", "-f", f"/tmp/core.{pid}"])
if not win:
    import resource
    resource.setrlimit(resource.RLIMIT_CORE, (resource.RLIM_INFINITY, resource.RLIM_INFINITY))
rounds = 0
while time.time() + min(limit, 300) < end:
    began, running = time.time(), []
    for c in cmds:
        out = tempfile.TemporaryFile()
        running.append((subprocess.Popen([exe] + c, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=out), out))
    while any(p.poll() is None for p, _ in running) and time.time() - began < limit: time.sleep(0.5)
    rounds += 1
    stuck = False
    for p, out in running:
        if p.poll() is None:
            stuck = True
            print("== STUCK after", rounds, "rounds, pid", p.pid)
            if win: subprocess.run(["tasklist"])
            else: subprocess.run(["ps", "-eLo", "pid,ppid,tid,stat,pcpu,time,comm"])
            stacks(p.pid); time.sleep(5); stacks(p.pid)
        out.seek(0); text = out.read().decode("utf-8", "replace")
        if not win and (p.poll() or 0) < 0: core(p.pid)
        if p.poll() != 0 or "seeks" in mode or "HUNT" in text or "stopped answering" in text: print(f"round {rounds}: exit {p.poll()} in {time.time() - began:.0f} s\n" + text[-6000:], flush=True)
        if p.poll() is None: p.kill()
    print(f"round {rounds} took {time.time() - began:.0f} s", flush=True)
    if stuck: sys.exit(1)
print("nothing got stuck in", rounds, "rounds")

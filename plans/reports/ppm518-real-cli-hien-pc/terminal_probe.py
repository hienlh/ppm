"""Open a scratch chat in a real browser, have the chat type a cmd line into a new terminal with run_in_terminal, press
Enter there as the user would, then have the chat read the terminal. The line prints R1=YES=R2 or R1=NO=R2 for
PPM_CHAT_TOKEN (the typed line itself shows !R! literally), never the value."""
import os, sqlite3, subprocess, sys

BASE = "http://127.0.0.1:8521"
with sqlite3.connect(r"file:D:\ppm-wt\ppm518-scratch\rust\ppm-rs.db?mode=ro", uri=True) as db:
    TOKEN = db.execute("SELECT token FROM auth").fetchone()[0]
project, sid = sys.argv[1], sys.argv[2]
env = dict(os.environ, SCRATCH_TOKEN=TOKEN)
node = subprocess.Popen(["node", r"D:\ppm-wt\ppm518-scratch\open-chat.mjs", f"{BASE}/project/{project}/chat/claude/{sid}"],
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
print("browser pid:", node.pid)
print(node.stdout.readline().strip())
ask = lambda text: subprocess.run([sys.executable, "-I", r"D:\ppm-wt\ppm518-scratch\ask.py", project, sid, text],
                                  capture_output=True, text=True, timeout=400).stdout
try:
    line = 'cmd /v:on /c "(if defined PPM_CHAT_TOKEN (set R=YES) else (set R=NO)) & echo R1=!R!=R2"'
    print(ask(f"Call the tool run_in_terminal once with exactly this command and nothing else: {line}  "
              "Then reply only 'typed'. Do not call read_terminal yet."))
    node.stdin.write("enter\n"); node.stdin.flush()
    print(node.stdout.readline().strip())
    print(ask("Call read_terminal for the terminal you just typed into and reply with the exact output line that "
              "starts with R1= (it is either R1=YES=R2 or R1=NO=R2). Ignore the typed command line itself."))
finally:
    try:
        node.stdin.write("close\n"); node.stdin.flush(); node.wait(timeout=30)
    except Exception:
        node.kill()
    print("browser exited:", node.poll())

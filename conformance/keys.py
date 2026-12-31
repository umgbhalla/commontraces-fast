"""Run a command at a terminal, with what a person types: python3 conformance/keys.py "yes\n" COMMAND...

What it says on stdout comes out, without the echo of what was typed. Its stderr is left out.
"""
import os
import pty
import subprocess
import sys
import termios

ours, theirs = pty.openpty()
how = termios.tcgetattr(theirs)
how[3] &= ~termios.ECHO
termios.tcsetattr(theirs, termios.TCSANOW, how)
p = subprocess.Popen(sys.argv[2:], stdin=theirs, stdout=theirs, stderr=subprocess.DEVNULL, start_new_session=True)
os.close(theirs)
os.write(ours, sys.argv[1].encode())
said = b""
while True:
    try:
        some = os.read(ours, 65536)
    except OSError:  # Linux says it this way when the other side is closed
        break
    if not some:
        break
    said += some
sys.stdout.write(said.decode().replace("\r\n", "\n"))
sys.stdout.flush()
sys.exit(p.wait())

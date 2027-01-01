"""signup_host.py — the sign-up window as its own process.

pywebview 6.x raises 'must be run on a main thread' from start(), and the
GUI's main thread is tkinter's mainloop — so the window lives in a child
process instead of the GUI's:

    pythonw signup_host.py --url URL --result FILE [--ttl 600] [--email E]
                                                          [--password P]

The child creates the window, delegates the page-side JS + poll to
signup_window (the spike-proven shape: poll on a daemon thread,
webview.start() on the main thread), and writes the verdict to --result
once the window closes:

    {"tok": …, "cookie": …, "lk": …}   harvest won
    {"gone": true, "cap": […]}         closed by hand, or ttl expired
                                       (cap = raw hook captures)

Written via a .tmp rename so the GUI's poller never reads half a file.
Exit 0 when a token came out, 1 otherwise. The GUI polls that file and
treats a child that died without writing as a hard error.

Every run also tees stdout/stderr to bp-signup-host-<pid>.log next to the
result file (the child is spawned CREATE_NO_WINDOW with no console), so
harvest's step prints — and any crash traceback — survive for diagnosis.
"""
import argparse
import json
import os
import sys
import threading

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import signup_window as sw


def main():
    ap = argparse.ArgumentParser(description="in-app PRO demo sign-up window")
    ap.add_argument("--url", required=True)
    ap.add_argument("--result", required=True)
    ap.add_argument("--ttl", type=float, default=600.0)
    ap.add_argument("--email", default=None)
    ap.add_argument("--password", default=None,
                    help="fill the password too (test/automation hook)")
    args = ap.parse_args()
    # Absolute: the GUI polls a relative path and could resolve it against
    # its own cwd; the host must write where the file is looked for.
    args.result = os.path.abspath(args.result)

    # Tee stdout/stderr to a log next to the result file: the child is
    # spawned CREATE_NO_WINDOW with no console, so harvest's step prints
    # ("waiting for the user to type", "login rejected — switching",
    # "register failed …") were all swallowed. From 2.2.6 every run leaves
    # bp-signup-host-<pid>.log behind, so the next failure is readable.
    logpath = os.path.join(os.path.dirname(args.result),
                           "bp-signup-host-%d.log" % os.getpid())
    _logf = None
    try:
        _logf = open(logpath, "w", encoding="utf-8")

        class _Tee:
            def __init__(self, *streams):
                self._streams = streams

            def write(self, d):
                for s in self._streams:
                    try:
                        s.write(d)
                    except Exception:
                        pass

            def flush(self):
                for s in self._streams:
                    try:
                        s.flush()
                    except Exception:
                        pass

        sys.stdout = _Tee(sys.stdout, _logf)
        sys.stderr = _Tee(sys.stderr, _logf)
    except OSError:
        _logf = None

    result = {"gone": True}
    try:
        import webview

        box = {}
        win = webview.create_window(sw.APP_WIN_TITLE, args.url,
                                    width=1020, height=780)

        def poll():
            box["result"] = sw.harvest(win, args.ttl,
                                       prefill={"email": args.email}
                                       if args.email else None,
                                       password=args.password)
            if box["result"].get("tok"):
                try:
                    win.destroy()
                except Exception:
                    pass

        threading.Thread(target=poll, daemon=True).start()
        webview.start()              # main thread; returns once closed
        result = box.get("result") or {"gone": True}
    except Exception:
        # A crash that killed the window without a verdict used to look
        # identical to "the user closed it". Now it is logged, and the
        # verdict names the log.
        import traceback
        try:
            print("signup_host: crash:\n" + traceback.format_exc(), flush=True)
        except Exception:
            pass
        result = {"gone": True,
                  "err": "host crashed — see %s" % os.path.basename(logpath)}
    finally:
        if _logf is not None:
            try:
                _logf.flush()
                _logf.close()
            except Exception:
                pass

    tmp = args.result + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(result, f)
    os.replace(tmp, args.result)     # atomic for the GUI's poller
    sys.exit(0 if result.get("tok") else 1)


if __name__ == "__main__":
    main()
"""signup_window.py — the PRO sign-up/sign-in window, page-side library.

The window itself runs in its own process (signup_host.py), because
pywebview 6.x raises 'must be run on a main thread' from start() and the
GUI's main thread is tkinter's mainloop. This module holds the shared
page-side pieces the host drives: the JS it injects, setup_page() and
harvest(). The host's shape is the spike-proven one — poll on a daemon
thread, webview.start() on the main thread:

    win = webview.create_window(APP_WIN_TITLE, url, width=1020, height=780)
    threading.Thread(target=poll, daemon=True).start()
    webview.start()

harvest() is the v1-v20 spike flow, not a passive observer: the site's
guard auto-solves the managed challenge in-window; once the user has
typed email + password and a slot token exists, harvest() posts the
auth request PAGE-SIDE (the SPA's own submit handler never fetches —
trusted physical clicks included), tries /api/account/login first, and
on a 4xx clicks the Create Account tab (the guard re-renders the slot
with action:"register" — the cf token is action-bound) and posts
/api/account/register. The 200 body carries top-level token/session_token
(pro_engine._store_auth_token reads exactly those); license_key is kept
when present, the cookie is best-effort (the session cookie is httpOnly;
bp_csrf_token is the visible fallback).

Spike evidence (_probe/wv_spike.py v1-v20): closed-shadow widget
auto-solves; field is type=email#bp-magic-email; page-side POST passes
the gate; login 401 + register 200 + login 200 all observed; the token
authenticates against /api/account/me.

The GUI's only use of this module is the `webview` probe: when
`signup_window.webview is not None`, the row's Sign up button spawns the
host instead of falling back to the scripted demo checkout.
"""
import json
import time

try:
    import webview
except ImportError:                     # dep missing → GUI degrades
    webview = None

APP_WIN_TITLE = "Beatport PRO sign-in — in-app browser"

# Dismiss the cookie banner when it covers the page ("Essential only").
DISMISS_COOKIE_JS = """(function(){ var bs=document.querySelectorAll('button,a');
  for(var i=0;i<bs.length;i++){ var t=bs[i].textContent.trim().toLowerCase();
    if(t==='essential only'){ bs[i].click(); return 'dismissed'; } }
  return 'no-banner' })()"""

# Open the auth modal: the header's "Sign In" is a plain <a>; the modal
# carries the Create Account tab either way (the register leg needs it).
CLICK_SIGNIN_JS = """(function(){ var bs=document.querySelectorAll('button, a');
  for (var i=0;i<bs.length;i++){ var t=bs[i].textContent.trim().toLowerCase();
    if (t==='sign in'||t==='log in'){ bs[i].click(); return bs[i].tagName+':'+t; } }
  return null })()"""

# The register leg: the modal's Create Account tab. The guard's
# MutationObserver re-renders the slot with action:"register".
CLICK_CREATE_JS = """(function(){ var bs=document.querySelectorAll('button');
  for (var i=0;i<bs.length;i++){ var t=bs[i].textContent.trim().toLowerCase();
    if (t==='create account'){ bs[i].click(); return 'tab-clicked'; } }
  return 'no-tab' })()"""

# Injected once after load: fixed top banner, idempotent via a window flag.
BANNER_JS = """(function () {
  if (window.__bpBanner) return; window.__bpBanner = 1;
  var d = document.createElement("div");
  d.textContent = "Beatport PRO \\u2014 type email + password. The app signs "
    + "you in (or creates the account), captures the session, then closes "
    + "this window.";
  d.style.cssText = "position:fixed;top:0;left:0;right:0;"
    + "z-index:2147483647;background:#20304f;color:#cdd8f4;"
    + "font:13px/1.5 'Segoe UI',Arial,sans-serif;padding:8px 14px;"
    + "border-bottom:1px solid #2c4066;";
  (document.body || document.documentElement).appendChild(d);
})()"""

# React-friendly fill: native value setter + input/change events, on the
# field the spike proved exists (#bp-magic-email). window.__bpCreds holds
# [email, password]; the password is whatever the user typed (CAPTURE_JS)
# or the host's --password test hook.
FILL_JS = """(function(){ var v=window.__bpCreds[0], p=window.__bpCreds[1];
  var set=Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype,'value').set;
  function fill(sel,val){ var n=document.querySelector(sel); if(!n) return 0;
    set.call(n,val);
    n.dispatchEvent(new Event('input',{bubbles:true}));
    n.dispatchEvent(new Event('change',{bubbles:true})); return 1; }
  var a=fill('#bp-magic-email,input[type=email],input[name=email],'
    +'input[name=username],input[autocomplete=email]',v);
  var b=fill('input[type=password],input[name=password]',p);
  return a+':'+b })()"""

EMVAL_JS = """(function(){ var n=document.querySelector(
  '#bp-magic-email,input[type=email]');
  var p=document.querySelector('input[type=password]');
  return JSON.stringify({em: n?n.value:null, pwLen: p?p.value.length:0}); })()"""

# Read what the user typed into the creds global (once both fields have
# content), so the register leg can refill after the tab switch re-renders
# the form empty.
CAPTURE_JS = """(function(){ var n=document.querySelector(
  '#bp-magic-email,input[type=email]');
  var p=document.querySelector('input[type=password]');
  if(n&&p&&n.value&&p.value){ window.__bpCreds=[n.value,p.value];
    return 'captured'; } return 'not-yet' })()"""

# Observe the guarded fetch/XHR — the net log travels back in the result
# file so a miss self-documents what the page actually returned.
HOOK_JS = """(function(){
  if (window.__bpHooked) return 'already'; window.__bpHooked = 1;
  window.__bpNet = [];
  function rec(u, s, b){
    u = String(u || '');
    if (u.indexOf('/api/') === -1) return;
    window.__bpNet.push(s + ' ' + u.slice(0, 90) + ' :: '
                        + String(b || '').slice(0, 300));
  }
  var of = window.fetch;
  window.fetch = function(){
    var a = arguments; var u = (a[0] && a[0].url) || a[0];
    return of.apply(this, a).then(function(r){
      try { r.clone().text().then(function(t){ rec(u, r.status, t); }); }
      catch(e){}
      return r;
    },
    function(e){ rec(u, 'REJ', String(e)); throw e; });
  };
  var ox = XMLHttpRequest.prototype.open, os = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.open = function(m, u){ this.__bpU = u;
    return ox.apply(this, arguments); };
  XMLHttpRequest.prototype.send = function(){
    var x = this;
    x.addEventListener('load', function(){
      rec(x.__bpU, x.status, x.responseText); });
    x.addEventListener('error', function(){ rec(x.__bpU, 'XREJ', ''); });
    return os.apply(this, arguments);
  };
  return 'hooked';
})()"""

# The page-side auth POST. The cf token is single-use per request and the
# guard re-arms the slot after every POST, so each phase posts exactly once.
POST_JS = """(function(){ var s=document.querySelector('.bp-turnstile-slot');
  var t=s&&s.dataset.bpTsToken; if(!t) return 'no-token';
  var pw=document.querySelector('input[type=password]');
  var em=document.querySelector('#bp-magic-email')
    ||document.querySelector('input[type=email]');
  if(!pw||!em) return 'no-fields pw='+!!pw+' em='+!!em;
  var act=window.__bpAction||'login';
  var body={email:em.value,password:pw.value,cf_token:t};
  fetch(act==='register'?'/api/account/register':'/api/account/login',{
    method:'POST',headers:{'Content-Type':'application/json'},
    body:JSON.stringify(body)}).then(function(r){ return r.text()
      .then(function(x){ window.__bpResp=x;
        window.__bpPost=r.status+' :: '+x.slice(0,600); }); })
    .catch(function(e){ window.__bpPost='REJ '+String(e); });
  return 'posted '+act+' tok-len '+t.length })()"""

# Slot state: action | token length | token prefix (for the fresh-token check).
SLOT_JS = """(function(){ var s=document.querySelector('.bp-turnstile-slot');
  if(!s) return 'no-slot|0|';
  var t=s.dataset.bpTsToken||'';
  return (s.dataset.bpTsAction||'?')+'|'+(t?t.length:'0')+'|'+t.slice(0,12); })()"""

STOK_JS = """(function(){ var s=document.querySelector('.bp-turnstile-slot');
  return (s&&s.dataset.bpTsToken)||''; })()"""

RESP_JS = "window.__bpResp||null"
NET_JS = "(JSON.stringify(window.__bpNet||[]))"
COOKIE_JS = "document.cookie||''"

# Session cookie first (httpOnly on the wire — visible only if the site
# ever exposes it), then the csrf cookie the server does set in-window.
_COOKIE_NAMES = ("beatport_account_session", "bp_csrf_token")

# Only the session cookie may enter the saved jar: a csrf value seeded as
# beatport_account_session makes the server resolve the garbage session
# and ignore a perfectly good Bearer token (observed live 2.2.2:
# token-only authenticated, token+csrf did not).
_SESSION_COOKIE_NAMES = ("beatport_account_session",)


def _pick_cookie(raw, names=_COOKIE_NAMES):
    for name in names:
        for part in (raw or "").split(";"):
            part = part.strip()
            if part.startswith(name + "="):
                return part[len(name) + 1:]
    return ""


def setup_page(win, prefill=None, password=None):
    """Cookie banner away, auth modal open, banner up, email prefilled,
    network hooked. All non-fatal: the user can click the page in."""
    scripts = [DISMISS_COOKIE_JS, CLICK_SIGNIN_JS, BANNER_JS, HOOK_JS]
    email = (prefill or {}).get("email") or ""
    if email or password:
        scripts.append('window.__bpCreds=["%s","%s"]'
                       % (email.replace('"', '\\"'),
                          (password or "").replace('"', '\\"')))
    scripts.append('window.__bpAction="login"')
    if email or password:
        scripts.append(FILL_JS)          # prefill now; password may be ""
    for script in scripts:
        try:
            win.evaluate_js(script)
        except Exception:
            pass


def _status_js(msg, retry):
    """The in-window status banner. The harvest's own auth POSTs are
    page-side fetches the SPA never sees, so without this the window shows
    a filled form and nothing else — the user can't tell 'working' from
    'stuck' (2.2.6: the live 'nothing happens' report). A failed register
    (e.g. 429) shows the server's own error plus a Retry button that sets
    window.__bpRetry for the harvest loop to pick up."""
    flag = "true" if retry else "false"
    return (
        "(function(){ var d=document.getElementById('bp-app-status');"
        "if(!d){ d=document.createElement('div'); d.id='bp-app-status';"
        "d.style.cssText='position:fixed;bottom:0;left:0;right:0;"
        "z-index:2147483647;background:#20304f;color:#cdd8f4;"
        "font:13px/1.5 Segoe UI,Arial,sans-serif;padding:8px 14px;"
        "border-top:1px solid #2c4066;';"
        "(document.body||document.documentElement).appendChild(d); }"
        "var t=d.firstChild;"
        "if(!t||t.nodeType!==3){ d.textContent='';"
        "t=document.createTextNode(''); d.appendChild(t); }"
        "t.nodeValue=" + json.dumps(msg) + ";"
        "var b=document.getElementById('bp-app-retry');"
        "if(" + flag + "&&!b){ b=document.createElement('button');"
        "b.id='bp-app-retry'; b.textContent='Retry sign-up';"
        "b.style.cssText='margin-left:12px;padding:3px 12px;cursor:pointer;"
        "background:#33507e;color:#e8eefc;border:1px solid #4a6ba8;"
        "border-radius:4px;font:13px Segoe UI';"
        "b.onclick=function(){ window.__bpRetry=Date.now(); };"
        "d.appendChild(b); }"
        "else if(!" + flag + "&&b){ b.parentNode.removeChild(b); }"
        "})()")


def show_status(win, msg, retry=False):
    try:
        win.evaluate_js(_status_js(msg, retry))
    except Exception:
        pass
    print("signup_window: status: %s" % msg[:160], flush=True)


def harvest(win, ttl=600.0, prefill=None, password=None):
    """Ready-wait (60 s), page setup, then the spike flow: wait for the
    slot token + typed fields, POST login, fall back to Create Account +
    register on a 4xx, harvest token/session_token from the 200 body.
    Always returns a dict: a win is {"tok", "cookie", "lk", "cap"} and a
    loss {"gone": true, "cap": …} — both carry "cap", the raw net log."""
    t0 = time.time()
    ready = None
    while time.time() - t0 < 60:
        try:
            ready = win.evaluate_js("document.readyState")
        except Exception:
            ready = None
        if ready == "complete":
            break
        time.sleep(0.5)
    if ready != "complete":
        return {"gone": True, "cap": "[]"}
    setup_page(win, prefill, password)

    def dump(js):
        try:
            return win.evaluate_js(js)
        except Exception:
            return None

    cap = "[]"
    phase = "login"
    posted = False
    creds_set = bool(password) or bool((prefill or {}).get("email"))
    last = -1
    last_retry = 0
    while time.time() - t0 < ttl:
        if getattr(win, "closed", False):
            return {"gone": True, "cap": cap}
        # Retry button (in-window banner): re-fire the current phase's POST
        # without restarting the window — the escape hatch for a rate-limited
        # register (429) that used to end the harvest silently.
        rt = dump("window.__bpRetry||0")
        if rt and rt != last_retry:
            last_retry = rt
            posted = False
            dump('window.__bpPost=null; window.__bpResp=null; "ok"')
            print("signup_window: user pressed Retry — re-posting %s" % phase,
                  flush=True)
            show_status(win, "Retrying %s…" % phase)
            continue
        el = time.time() - t0
        st = dump(SLOT_JS) or "no-slot|0|"
        parts = st.split("|")
        action, slen = parts[0], 0
        try:
            slen = int(parts[1])
        except (ValueError, IndexError):
            slen = 0
        if slen > 20 and not posted:
            if not creds_set:
                if dump(CAPTURE_JS) != "captured":
                    if el // 20 != last:
                        last = int(el) // 20
                        print("signup_window: t=%.0fs %s — waiting for the "
                              "user to type email + password" % (el, st),
                              flush=True)
                    time.sleep(1.5)
                    continue
                creds_set = True
                show_status(win, "Email + password captured — signing in…")
            if action == "register" and phase == "login":
                phase = "register"
                dump('window.__bpAction="register"')
            for _ in range(4):
                f2 = dump(FILL_JS)
                v2 = dump(EMVAL_JS)
                try:
                    want = json.loads(v2 or "{}")
                except ValueError:
                    want = {}
                if f2 == "1:1" and want.get("em") and want.get("pwLen", 0) > 0:
                    break
                time.sleep(1.0)
            r = dump(POST_JS)
            print("signup_window: post(%s): %s | %s" % (phase, r, st),
                  flush=True)
            if r and r.startswith("posted"):
                posted = True
                show_status(win, "Posted %s — waiting for the server…" % phase)
        post = dump("window.__bpPost||null")
        if post and not post.startswith(("ERR", "no-")):
            try:
                cap = dump(NET_JS) or cap
            except Exception:
                pass
            print("signup_window: verdict (%.0fs): %s" % (el, post[:200]),
                  flush=True)
            if post.startswith("2"):
                raw = dump(RESP_JS) or "{}"
                try:
                    obj = json.loads(raw)
                except ValueError:
                    obj = {}
                tok = obj.get("token") or obj.get("session_token")
                if tok:
                    # The demo license auto-grants at register (source
                    # "auto_grant", attached <1 s after the account row);
                    # the auth response's account block carries it as
                    # licenses[0].public_id — capture it here so the save
                    # never hunts for a key in the inbox.
                    acc = obj.get("account") or {}
                    lics = acc.get("licenses") or []
                    pub = ((lics[0].get("public_id") or "")
                           if lics and isinstance(lics[0], dict) else "")
                    show_status(win, "Session captured — closing window…")
                    return {"tok": tok,
                            "cookie": _pick_cookie(dump(COOKIE_JS) or "",
                                                   names=_SESSION_COOKIE_NAMES),
                            "lk": obj.get("license_key") or pub,
                            "em": acc.get("email") or obj.get("email") or "",
                            "cap": cap}
                print("signup_window: 2xx but no token in body: %s"
                      % raw[:200], flush=True)
            if phase == "login":
                phase = "register"
                posted = False
                dump('window.__bpAction="register"; window.__bpPost=null;'
                     'window.__bpResp=null; "switched"')
                print("signup_window: login rejected — switching to the "
                      "Create Account tab", flush=True)
                show_status(win, "Sign-in rejected (%s) — no account yet; "
                                 "switching to Create Account…"
                            % (post.split(" ")[0] if post else "?"))
                dump(CLICK_CREATE_JS)
                seen = (dump(STOK_JS) or "")[:40]
                fresh = ""
                while time.time() - t0 < ttl - 60:
                    t = (dump(STOK_JS) or "")[:40]
                    sa = dump(SLOT_JS) or ""
                    if t and t != seen and sa.startswith("register"):
                        fresh = t
                        break
                    time.sleep(2.0)
                if not fresh:
                    print("signup_window: no register token before TTL",
                          flush=True)
                continue
            # A register-side 4xx (e.g. 429 "Too many registration attempts")
            # used to end the harvest here with a silent {"gone": true}. Now
            # it shows the server's own error in the window with a Retry
            # button and keeps looping, so a rate-limited register can be
            # re-fired without restarting. TTL / window-close still end it.
            err = ""
            try:
                err = (json.loads(dump(RESP_JS) or "{}") or {}).get("error") or ""
            except ValueError:
                err = ""
            print("signup_window: register failed — %s" % post[:160],
                  flush=True)
            show_status(win, "Create account: %s" % (err or post[:120]),
                        retry=True)
            posted = True          # don't re-post until Retry is pressed
            dump('window.__bpPost=null; "cleared"')
            continue
        if el // 20 != last:
            last = int(el) // 20
            print("signup_window: t=%.0fs %s" % (el, st), flush=True)
        time.sleep(1.5)
    print("signup_window: TTL %.0fs expired" % ttl, flush=True)
    try:
        cap = dump(NET_JS) or cap
    except Exception:
        pass
    return {"gone": True, "cap": cap}
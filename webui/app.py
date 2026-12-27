"""
Parental Controller – simple management web UI.

Usage:
    cd webui
    pip install -r requirements.txt
    SERVER_URL=http://localhost:8080 python app.py
"""

import json
import math
import os
import re
import requests
from datetime import date, timedelta, datetime, timezone
from functools import wraps
from flask import (Flask, render_template, request, redirect, url_for,
                   session, flash, g, send_from_directory, jsonify)

app = Flask(__name__)
app.secret_key = os.environ.get("SECRET_KEY", "dev-secret-change-me")
app.permanent_session_lifetime = timedelta(days=30)

# ── i18n ───────────────────────────────────────────────────────────────────────

SUPPORTED_LANGS = ['en', 'es', 'fr', 'de', 'pt', 'pl', 'hu']
_TRANSLATIONS: dict = {}

def _load_translations():
    trans_dir = os.path.join(os.path.dirname(__file__), 'translations')
    for lang in SUPPORTED_LANGS:
        path = os.path.join(trans_dir, f'{lang}.json')
        try:
            with open(path, encoding='utf-8') as f:
                _TRANSLATIONS[lang] = json.load(f)
        except Exception as e:
            print(f"Warning: could not load translation {lang}: {e}")
    if 'en' not in _TRANSLATIONS:
        _TRANSLATIONS['en'] = {}

_load_translations()

def _lang():
    return session.get('lang', 'en') if session else 'en'

def t(key, **kwargs):
    """Look up a translation key in the current language, with English fallback."""
    lang = _lang()
    trans = _TRANSLATIONS.get(lang, _TRANSLATIONS.get('en', {}))
    text = trans.get(key) or _TRANSLATIONS.get('en', {}).get(key, key)
    if kwargs:
        try:
            text = text.format(**kwargs)
        except Exception:
            pass
    return text

def _tlist(key, default):
    """Look up a list-valued translation key, with English fallback."""
    trans = _TRANSLATIONS.get(_lang(), _TRANSLATIONS.get('en', {}))
    return trans.get(key) or _TRANSLATIONS.get('en', {}).get(key, default)

def days():
    """Return localized short day names Mon…Sun."""
    return _tlist('days', ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'])

app.jinja_env.globals['t'] = t
app.jinja_env.globals['days'] = days
app.jinja_env.globals['SUPPORTED_LANGS'] = SUPPORTED_LANGS

# ── template filters ───────────────────────────────────────────────────────────

@app.template_filter('ts_date')
def ts_date(ts):
    """Format a Unix timestamp as YYYY-MM-DD."""
    try:
        return datetime.fromtimestamp(int(ts), tz=timezone.utc).strftime('%Y-%m-%d')
    except Exception:
        return '—'


@app.template_filter('time_ago')
def time_ago(ts):
    """Format a Unix timestamp as 'now', '5m ago', '2h ago', or 'May 3', in the UI language."""
    if ts is None:
        return '—'
    try:
        dt = datetime.fromtimestamp(int(ts), tz=timezone.utc)
        diff = int((datetime.now(tz=timezone.utc) - dt).total_seconds())
        if diff < 60:
            return t('agents.now')
        if diff < 3600:
            return t('ago.minutes', n=diff // 60)
        if diff < 86400:
            return t('ago.hours', n=diff // 3600)
        months = _tlist('months', ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
                                   'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'])
        return t('ago.date', day=dt.day, month=months[dt.month - 1])
    except Exception:
        return str(ts)


@app.template_filter('fmt_secs')
def fmt_secs(s):
    """Format seconds like fmt_mins; under a minute shows '<1m'."""
    try:
        s = int(s or 0)
    except (ValueError, TypeError):
        return str(s)
    if 0 < s < 60:
        return '<1m'
    return fmt_mins(s // 60)


@app.template_filter('fmt_mins')
def fmt_mins(m):
    """Format minutes as '1h 30m', '45m', '0m', or '—' for None."""
    if m is None:
        return '—'
    try:
        m = int(m)
    except (ValueError, TypeError):
        return str(m)
    if m <= 0:
        return '0m'
    h, rem = divmod(m, 60)
    if h and rem:
        return f'{h}h {rem}m'
    if h:
        return f'{h}h'
    return f'{rem}m'

SERVER = os.environ.get("SERVER_URL", "http://localhost:8080").rstrip("/")
API = f"{SERVER}/api/v1"

COMMON_TIMEZONES = [
    ("Africa", ["Africa/Cairo", "Africa/Johannesburg", "Africa/Lagos", "Africa/Nairobi"]),
    ("America", ["America/Anchorage", "America/Argentina/Buenos_Aires", "America/Bogota",
                 "America/Chicago", "America/Denver", "America/Los_Angeles", "America/Mexico_City",
                 "America/New_York", "America/Phoenix", "America/Sao_Paulo", "America/Toronto",
                 "America/Vancouver"]),
    ("Asia", ["Asia/Bangkok", "Asia/Colombo", "Asia/Dubai", "Asia/Hong_Kong", "Asia/Jakarta",
              "Asia/Karachi", "Asia/Kolkata", "Asia/Kuala_Lumpur", "Asia/Seoul",
              "Asia/Shanghai", "Asia/Singapore", "Asia/Taipei", "Asia/Tokyo"]),
    ("Atlantic", ["Atlantic/Reykjavik"]),
    ("Australia", ["Australia/Adelaide", "Australia/Brisbane", "Australia/Melbourne",
                   "Australia/Perth", "Australia/Sydney"]),
    ("Europe", ["Europe/Amsterdam", "Europe/Athens", "Europe/Belgrade", "Europe/Berlin",
                "Europe/Brussels", "Europe/Bucharest", "Europe/Budapest", "Europe/Copenhagen",
                "Europe/Dublin", "Europe/Helsinki", "Europe/Istanbul", "Europe/Kiev",
                "Europe/Lisbon", "Europe/London", "Europe/Madrid", "Europe/Moscow",
                "Europe/Oslo", "Europe/Paris", "Europe/Prague", "Europe/Rome",
                "Europe/Sofia", "Europe/Stockholm", "Europe/Vienna", "Europe/Warsaw",
                "Europe/Zurich"]),
    ("Pacific", ["Pacific/Auckland", "Pacific/Fiji", "Pacific/Honolulu"]),
    ("UTC", ["UTC"]),
]


# ── helpers ───────────────────────────────────────────────────────────────────

def time_requests(profile_id=None):
    """Children's requests for more time that wait for an answer (#23)."""
    r = api("GET", "/time-requests")
    found = r.json().get("requests", []) if r is not None and r.ok else []
    for q in found:
        if q.get("group_id"):
            q["group_label"] = group_name({"builtin": q.get("group_builtin"), "name": q.get("group_name")})
    return [q for q in found if profile_id is None or q.get("profile_id") == profile_id]

def api(method, path, **kwargs):
    token = session.get("token")
    headers = kwargs.pop("headers", {})
    if token:
        headers["Authorization"] = f"Bearer {token}"
    try:
        r = requests.request(method, f"{API}{path}", headers=headers,
                             timeout=5, **kwargs)
        if r.status_code == 401:
            g.session_expired = True
        elif r.status_code == 403 and _error_code(r) == "password_change_required":
            # Another admin reset our password while we were logged in.
            session["must_change_password"] = True
        return r
    except requests.ConnectionError:
        return None


def _error_code(r):
    try:
        return r.json().get("code")
    except ValueError:
        return None


def require_login(f):
    @wraps(f)
    def wrapper(*args, **kwargs):
        if "token" not in session:
            return redirect(url_for("login"))
        # The server refuses everything else until the password set by another
        # admin is replaced; send the user straight to the form.
        if session.get("must_change_password") and request.endpoint != "change_password":
            return redirect(url_for("change_password"))
        g.session_expired = False
        result = f(*args, **kwargs)
        if g.session_expired:
            session.clear()
            flash(t("flash.session_expired"), "warning")
            return redirect(url_for("login"))
        if session.get("must_change_password") and request.endpoint != "change_password":
            return redirect(url_for("change_password"))
        return result
    return wrapper


# ── server updates ─────────────────────────────────────────────────────────────

UPDATE_DOCS_URL = "https://github.com/adambie/screenguard/blob/main/docs/install.md#updating-the-server"

@app.context_processor
def server_release():
    """For a logged-in admin: the server's version and whether a newer release
    exists, for the notice on every page."""
    if "token" not in session:
        return {}
    r = api("GET", "/version")
    release = dict(r.json()) if r is not None and r.ok else {}
    if release.get("update_available"):
        s = api("GET", "/settings")
        release["agents_wait"] = bool(s is not None and s.ok and s.json().get("auto_update_agents"))
    return {"server_release": release, "update_docs_url": UPDATE_DOCS_URL}


# ── auth ──────────────────────────────────────────────────────────────────────

@app.route("/sw.js")
def service_worker():
    return send_from_directory(app.static_folder, "sw.js",
                               mimetype="application/javascript")


@app.route("/", methods=["GET"])
def index():
    if "token" in session:
        return redirect(url_for("dashboard"))
    return redirect(url_for("login"))


@app.route("/set-language", methods=["POST"])
def set_language():
    lang = request.form.get("lang", "en")
    if lang in SUPPORTED_LANGS:
        session["lang"] = lang
    next_url = request.form.get("next") or url_for("dashboard")
    return redirect(next_url)


@app.route("/login", methods=["GET", "POST"])
def login():
    # Check if setup is needed.
    setup_needed = False
    r = api("GET", "/auth/status")
    if r is None:
        flash(t("flash.server_unreachable", server=SERVER), "danger")
    elif r.ok:
        setup_needed = r.json().get("setup_needed", False)

    if request.method == "POST":
        action = request.form.get("action")
        username = request.form["username"]
        password = request.form["password"]

        if action == "setup":
            body = {"username": username, "password": password,
                    "auto_update_agents": request.form.get("auto_update") == "on"}
            # the browser's timezone, filled in by the setup page
            if request.form.get("timezone"):
                body["timezone"] = request.form["timezone"]
            r = api("POST", "/auth/setup", json=body)
            if r and r.status_code == 201:
                flash(t("flash.admin_created"), "success")
                return redirect(url_for("login"))
            else:
                flash(t("flash.setup_failed", error=r.json().get('error') if r else 'no response'), "danger")
        else:
            r = api("POST", "/auth/login", json={"username": username, "password": password})
            if r and r.status_code == 200:
                data = r.json()
                if request.form.get("keep_signed_in"):
                    session.permanent = True
                session["token"] = data["token"]
                session["username"] = username
                if data.get("must_change_password"):
                    session["must_change_password"] = True
                    return redirect(url_for("change_password"))
                return redirect(url_for("dashboard"))
            else:
                flash(t("flash.invalid_credentials"), "danger")

    return render_template("login.html", setup_needed=setup_needed)


@app.route("/logout")
def logout():
    session.clear()
    return redirect(url_for("login"))


# ── dashboard ─────────────────────────────────────────────────────────────────

@app.route("/dashboard")
@require_login
def dashboard():
    r = api("GET", "/dashboard")
    data = r.json() if r and r.ok else {"profiles": [], "pending_agents": 0}
    rq = api("GET", "/app-requests")
    app_requests = rq.json().get("requests", []) if rq and rq.ok else []
    return render_template("dashboard.html", data=data, app_requests=app_requests,
                           time_requests=time_requests())


# ── agents ────────────────────────────────────────────────────────────────────

@app.route("/agents")
@require_login
def agents():
    r = api("GET", "/agents")
    agents_list = r.json().get("agents", []) if r and r.ok else []
    return render_template("agents.html", agents=agents_list)


@app.route("/agents/<agent_id>")
@require_login
def agent_detail(agent_id):
    r = api("GET", f"/agents/{agent_id}")
    agent = r.json() if r and r.ok else {}
    r2 = api("GET", f"/agents/{agent_id}/users")
    users = r2.json().get("users", []) if r2 and r2.ok else []
    r3 = api("GET", "/profiles")
    profiles = r3.json().get("profiles", []) if r3 and r3.ok else []
    return render_template("agent.html", agent=agent, users=users, profiles=profiles)


@app.route("/agents/<agent_id>/accept", methods=["POST"])
@require_login
def accept_agent(agent_id):
    code = request.form.get("pairing_code", "").strip()
    r = api("POST", f"/agents/{agent_id}/accept", json={"pairing_code": code})
    if r is not None and r.ok:
        flash(t("flash.agent_accepted"), "success")
        return redirect(url_for("agents"))
    err = r.json() if r is not None and r.headers.get("content-type", "").startswith("application/json") else {}
    if err.get("code") == "wrong_code":
        left = err.get("attempts_left", 0)
        flash(t("flash.wrong_pairing_code", attempts_left=left) if left
              else t("flash.pairing_attempts_exhausted"), "danger")
    elif err.get("code") == "not_waiting":
        flash(t("flash.agent_not_waiting"), "warning")
    else:
        flash(t("flash.agent_accept_failed", error=err.get("error", "no response")), "danger")
    # Back to wherever the code was entered (list or detail page), same site only.
    ref = request.referrer or ""
    return redirect(ref if ref.startswith(request.host_url) else url_for("agents"))


@app.route("/agents/<agent_id>/delete", methods=["POST"])
@require_login
def delete_agent(agent_id):
    r = api("DELETE", f"/agents/{agent_id}")
    if r and r.ok:
        flash(t("flash.agent_deleted"), "success")
    else:
        flash(t("flash.lock_failed"), "danger")
    return redirect(url_for("agents"))


@app.route("/agents/<agent_id>/undo-delete", methods=["POST"])
@require_login
def undo_delete_agent(agent_id):
    r = api("POST", f"/agents/{agent_id}/undo-delete")
    flash(t("flash.deletion_cancelled") if (r and r.ok) else t("flash.cancel_failed"),
          "success" if (r and r.ok) else "danger")
    return redirect(url_for("agents"))


@app.route("/agents/<agent_id>/force-delete", methods=["POST"])
@require_login
def force_delete_agent(agent_id):
    r = api("POST", f"/agents/{agent_id}/force-delete")
    flash(t("flash.agent_removed") if (r and r.ok) else t("flash.force_delete_failed"),
          "success" if (r and r.ok) else "danger")
    return redirect(url_for("agents"))


@app.route("/agents/<agent_id>/logs")
@require_login
def agent_logs(agent_id):
    r = api("GET", f"/agents/{agent_id}/logs")
    if r and r.ok:
        return jsonify(r.json())
    error = r.json().get("error", "Unknown error") if r else "Request failed"
    return jsonify({"error": error}), (r.status_code if r else 500)


@app.route("/agents/<agent_id>/update", methods=["POST"])
@require_login
def update_agent(agent_id):
    r = api("POST", f"/agents/{agent_id}/update")
    if r and r.ok:
        flash(t("flash.agent_update_triggered"), "success")
    else:
        error = r.json().get("error", "") if r else ""
        flash(t("flash.agent_update_failed") + (f": {error}" if error else ""), "danger")
    return redirect(url_for("agent_detail", agent_id=agent_id))


@app.route("/agents/<agent_id>/rename", methods=["POST"])
@require_login
def rename_agent(agent_id):
    name = request.form.get("display_name", "").strip()
    if name:
        api("PATCH", f"/agents/{agent_id}", json={"display_name": name})
    return redirect(url_for("agent_detail", agent_id=agent_id))


@app.route("/agent-users/<user_id>/link", methods=["POST"])
@require_login
def link_agent_user(user_id):
    profile_id = request.form.get("profile_id") or None
    status = "managed" if profile_id else "unmanaged"
    r = api("PATCH", f"/agent-users/{user_id}",
            json={"profile_id": profile_id, "status": status})
    agent_id = request.form.get("agent_id")
    if r and r.ok:
        flash(t("flash.user_linked") if profile_id else t("flash.user_unlinked"), "success")
    else:
        flash(t("flash.user_link_failed"), "danger")
    return redirect(url_for("agent_detail", agent_id=agent_id))


# ── profiles ──────────────────────────────────────────────────────────────────

@app.route("/profiles")
@require_login
def profiles():
    return redirect(url_for("dashboard"))


@app.route("/profiles/create", methods=["POST"])
@require_login
def create_profile():
    name = request.form.get("display_name", "").strip()
    if not name:
        flash(t("flash.name_required"), "warning")
        return redirect(url_for("dashboard"))
    r = api("POST", "/profiles", json={"display_name": name})
    if r and r.ok:
        flash(t("flash.profile_created", name=name), "success")
    else:
        flash(t("flash.profile_create_failed"), "danger")
    return redirect(url_for("dashboard"))


@app.route("/profiles/<profile_id>")
@require_login
def profile_detail(profile_id):
    r = api("GET", f"/profiles/{profile_id}")
    if not r or not r.ok:
        flash(t("flash.profile_not_found"), "danger")
        return redirect(url_for("dashboard"))
    data = r.json()

    r2 = api("GET", f"/profiles/{profile_id}/status")
    status = r2.json().get("profile") if r2 and r2.ok else {}

    r_agents = api("GET", "/agents")
    agents_by_id = {a["id"]: a for a in (r_agents.json().get("agents", []) if r_agents and r_agents.ok else [])}
    for u in data.get("agent_users", []):
        u["agent_hostname"] = agents_by_id.get(str(u.get("agent_id", "")), {}).get("hostname", "?")
    # computers of this child whose agent can't apply app limits yet (older agent)
    no_app_limits = sorted({agents_by_id[a]["display_name"] for a in
                            {str(u.get("agent_id", "")) for u in data.get("agent_users", [])}
                            if a in agents_by_id and not agents_by_id[a].get("app_usage_available")})

    today_date = date.today()
    week_offset = int(request.args.get('week', 0))
    week_start = today_date - timedelta(days=today_date.weekday()) + timedelta(weeks=week_offset)
    week_end = week_start + timedelta(days=6)

    r3 = api("GET", f"/profiles/{profile_id}/usage",
             params={"from": str(week_start), "to": str(week_end)})
    usage = r3.json().get("usage", []) if r3 and r3.ok else []

    board = build_board(profile_id)

    r_ap = api("GET", f"/profiles/{profile_id}/app-approvals")
    approvals = r_ap.json() if r_ap and r_ap.ok else {"enabled": False, "apps": []}
    approvals["will_allow"] = []
    if not approvals.get("enabled"):
        # what turning the mode on would keep allowed: every app this child used
        r_used = api("GET", f"/profiles/{profile_id}/app-usage", params={"range": "total"})
        undecided_or_no = {a["app_id"] for a in approvals.get("apps", []) if a.get("status") != "approved"}
        approvals["will_allow"] = [a["name"] for a in (r_used.json().get("apps", []) if r_used and r_used.ok else [])
                                   if a["app_id"] not in undecided_or_no]  # earlier decisions are kept

    sites = site_state(profile_id)
    r_me = api("GET", "/auth/me")
    admin_tz = (r_me.json().get("timezone") if r_me and r_me.ok else None) or "UTC"

    usage_by_date = {u['date']: u for u in usage}
    max_used = max((u.get('used_minutes') or 0 for u in usage), default=0)
    chart_max = max(math.ceil(max_used / 15) * 15, 15)

    week_bars = []
    for i in range(7):
        day = week_start + timedelta(days=i)
        u = usage_by_date.get(str(day), {})
        used = u.get('used_minutes') or 0
        limit = u.get('limit_minutes')
        adj = u.get('adjustments_minutes') or 0
        eff_limit = (limit + adj) if limit is not None else None
        pct = min(int(used / chart_max * 100), 100)
        over = eff_limit is not None and used > eff_limit
        warn = eff_limit is not None and eff_limit > 0 and used / eff_limit >= 0.75
        week_bars.append({
            'date': str(day),
            'day_name': day.strftime('%a'),
            'is_today': day == today_date,
            'is_future': day > today_date,
            'used': used,
            'limit': limit,
            'eff_limit': eff_limit,
            'pct': pct,
            'over': over,
            'warn': warn,
        })

    # computers whose agent can only do part of a parent pass (it says what it can)
    needs_update_for_pass = sorted({a["agent_name"] for a in (status or {}).get("agents", [])
                                    if not a.get("pass_supported")})

    return render_template("profile.html",
                           time_requests=time_requests(profile_id),
                           needs_update_for_pass=needs_update_for_pass,
                           profile=data["profile"],
                           schedules=data.get("schedules", []),
                           limits=data.get("daily_limits", []),
                           agent_users=data.get("agent_users", []),
                           status=status,
                           preserve_tasks_on_lock=data.get("preserve_tasks_on_lock", False),
                           lockout_grace_minutes=data.get("lockout_grace_minutes", 5),
                           # None: an older server. A refused save shows what was typed.
                           warnings=g.get("warning_draft", data.get("warnings")),
                           sites=sites,
                           admin_tz=admin_tz,
                           board=board,
                           no_app_limits=no_app_limits,
                           approvals=approvals,
                           week_bars=week_bars,
                           week_max=chart_max,
                           week_offset=week_offset,
                           week_start=week_start,
                           week_end=week_end,
                           today=str(today_date))


@app.route("/profiles/<profile_id>/apps")
@require_login
def profile_apps(profile_id):
    r = api("GET", f"/profiles/{profile_id}")
    if not r or not r.ok:
        flash(t("flash.profile_not_found"), "danger")
        return redirect(url_for("dashboard"))
    profile = r.json()["profile"]

    rng = request.args.get("range", "day")
    if rng not in ("day", "week", "total"):
        rng = "day"
    today_date = date.today()
    try:
        day = date.fromisoformat(request.args.get("date", ""))
    except ValueError:
        day = today_date
    day = min(day, today_date)

    r2 = api("GET", f"/profiles/{profile_id}/app-usage", params={"range": rng, "date": str(day)})
    data = r2.json() if r2 and r2.ok else {}
    apps = data.get("apps", [])
    top = max((a["seconds"] for a in apps), default=0)
    for a in apps:
        a["pct"] = max(int(a["seconds"] / top * 100), 1) if top else 0

    groups = []
    for g in data.get("groups", []):
        if g["seconds"] <= 0 and g.get("limit_minutes") is None:
            continue
        limit_s = g["limit_minutes"] * 60 if g.get("limit_minutes") is not None else None
        scale = max(limit_s or 0, top, g["seconds"], 1)
        groups.append(dict(g, display_name=group_name(g), pct=int(g["seconds"] / scale * 100),
                           over=limit_s is not None and g["seconds"] > limit_s))

    week = []
    if rng == "week":
        day_list = data.get("days", [])
        week_top = max((d["seconds"] for d in day_list), default=0)
        names = days()
        for i, d in enumerate(day_list):
            week.append({
                "name": names[i] if i < len(names) else d["date"],
                "date": d["date"],
                "seconds": d["seconds"],
                "pct": int(d["seconds"] / week_top * 100) if week_top else 0,
                "is_today": d["date"] == str(today_date),
            })

    step = {"day": timedelta(days=1), "week": timedelta(days=7)}.get(rng)
    return render_template("profile_apps.html",
                           profile=profile,
                           range=rng,
                           day=day,
                           period_from=data.get("from"),
                           period_to=data.get("to"),
                           apps=apps,
                           groups=groups,
                           total_seconds=data.get("total_seconds", 0),
                           week=week,
                           available=data.get("app_usage_available", True),
                           prev_date=str(day - step) if step else None,
                           next_date=str(day + step) if step and day + step <= today_date else None,
                           today=str(today_date))


# ── apps & app groups ─────────────────────────────────────────────────────────

# Toolkit/desktop categories that say nothing about what an app is for.
_GENERIC_CATEGORIES = {"GTK", "GNOME", "Qt", "KDE", "XFCE", "X-GNOME-Utilities", "X-XFCE",
                       "Application", "Utility", "System", "Settings"}


def group_name(g):
    """Translated name for a predefined group the parent hasn't renamed."""
    defaults = {"games": "Games", "browsers": "Web browsers", "tools": "Tools", "system": "System", "blocked": "Blocked"}
    if g.get("builtin") in defaults and g.get("name") == defaults[g["builtin"]]:
        return t(f"groups.builtin_{g['builtin']}")
    return g.get("name", "")


def rule_label(rule, names):
    kind, value = rule.get("kind"), rule.get("value", "")
    if kind == "prefix":
        return {"steam:": t("groups.rule_steam"), "minecraft:": t("groups.rule_minecraft")}.get(value, value)
    if kind == "category":
        return t("groups.rule_category", category=value)
    return names.get(value, value)


app.jinja_env.globals['group_name'] = group_name


def build_board(profile_id):
    """Everything a child's Apps & limits board needs, as plain JSON."""
    r = api("GET", f"/profiles/{profile_id}/apps")
    data = r.json() if r and r.ok else {"apps": [], "groups": [], "weekday": 0}
    r_ap = api("GET", f"/profiles/{profile_id}/app-approvals")
    approvals = r_ap.json() if r_ap and r_ap.ok else {"enabled": False, "apps": []}
    new_apps = {a["app_id"] for a in approvals.get("apps", []) if a.get("status") == "pending"}
    apps_list, groups = data.get("apps", []), data.get("groups", [])
    names = {a["app_id"]: a["name"] for a in apps_list}
    apps = {}
    for a in apps_list:
        source = {"flatpak": "Flatpak", "snap": "Snap", "steam": "Steam", "wine": "Windows (Wine)"}.get(a["app_id"].split(":")[0])
        apps[a["app_id"]] = {
            "name": a["name"],
            "sub": source or next((c for c in a.get("categories", []) if c not in _GENERIC_CATEGORIES), ""),
            "group": a.get("group"),
            "today": a.get("today_seconds", 0),
            "new": a["app_id"] in new_apps,   # blocked as new; the parents haven't looked yet
        }
    out_groups = []
    for g in groups:
        out_groups.append({
            "id": g["id"],
            "name": group_name(g),
            "builtin": g.get("builtin"),
            "auto": [{"id": r["id"], "label": rule_label(r, names)} for r in g.get("rules", [])
                     if not r.get("exclude") and r.get("kind") != "app_id"],
            "excludes": [{"id": r["id"], "label": rule_label(r, names)} for r in g.get("rules", []) if r.get("exclude")],
            "members": sorted((aid for aid, a in apps.items() if a["group"] == g["id"]), key=lambda i: apps[i]["name"].lower()),
            "limits": {str(l["day_of_week"]): l["allowed_minutes"] for l in g.get("limits", [])},
            "adjustment": g.get("adjustment_today", 0),
            "today": g.get("today_seconds", 0),
        })
    ungrouped = sorted((aid for aid, a in apps.items() if not a["group"]), key=lambda i: apps[i]["name"].lower())
    categories = sorted({c for a in apps_list for c in a.get("categories", []) if c not in _GENERIC_CATEGORIES})
    return {"apps": apps, "groups": out_groups, "ungrouped": ungrouped, "categories": categories,
            "weekday": data.get("weekday", 0), "block_new": bool(approvals.get("enabled"))}


@app.route("/apps")
@require_login
def apps():
    # apps and groups are managed per child now, on each profile page
    return redirect(url_for("dashboard"))


def _board_result(profile_id, ok, **extra):
    body = {"ok": bool(ok), "state": build_board(profile_id)}
    body.update(extra)
    return jsonify(body), (200 if ok else 400)


def _new_group_name(profile_id, base):
    taken = {g["name"] for g in build_board(profile_id)["groups"]}
    if base not in taken:
        return base
    n = 2
    while f"{base} {n}" in taken:
        n += 1
    return f"{base} {n}"


@app.route("/profiles/<profile_id>/apps/api/move", methods=["POST"])
@require_login
def board_move(profile_id):
    """Drag an app into a group (moves it there) or to Unmanaged (no group at all)."""
    body = request.get_json(silent=True) or {}
    app_id, group_id, from_group = body.get("app_id", ""), body.get("group_id"), body.get("from_group")
    base = f"/profiles/{profile_id}/app-groups"
    if group_id:
        r = api("POST", f"{base}/{group_id}/membership", json={"app_id": app_id, "member": True})
        return _board_result(profile_id, r and r.ok)
    # Unmanaged means no group at all: taking it out of one group can let another
    # pick it up automatically (category, Steam…), so exclude it there too
    r, group = None, from_group
    for _ in range(5):
        if not group:
            break
        r = api("POST", f"{base}/{group}/membership", json={"app_id": app_id, "member": False})
        if not r or not r.ok:
            break
        group = build_board(profile_id)["apps"].get(app_id, {}).get("group")
    return _board_result(profile_id, r is None or r.ok)


@app.route("/profiles/<profile_id>/apps/api/new-group", methods=["POST"])
@require_login
def board_new_group(profile_id):
    """Start a group from one app (dropped on "New group") or two (one dropped on the other)."""
    app_ids = [a for a in (request.get_json(silent=True) or {}).get("app_ids", []) if a][:2]
    r = api("POST", f"/profiles/{profile_id}/app-groups", json={"name": _new_group_name(profile_id, t("board.new_group_name"))})
    if not r or not r.ok:
        return _board_result(profile_id, False)
    gid = r.json()["id"]
    for a in app_ids:
        r = api("POST", f"/profiles/{profile_id}/app-groups/{gid}/membership", json={"app_id": a, "member": True})
        if not r or not r.ok:
            return _board_result(profile_id, False, new_group=gid)
    return _board_result(profile_id, True, new_group=gid)


@app.route("/profiles/<profile_id>/apps/api/group/<group_id>/rename", methods=["POST"])
@require_login
def board_rename(profile_id, group_id):
    r = api("PATCH", f"/profiles/{profile_id}/app-groups/{group_id}",
            json={"name": (request.get_json(silent=True) or {}).get("name", "")})
    return _board_result(profile_id, r and r.ok)


@app.route("/profiles/<profile_id>/apps/api/group/<group_id>/delete", methods=["POST"])
@require_login
def board_delete(profile_id, group_id):
    r = api("DELETE", f"/profiles/{profile_id}/app-groups/{group_id}")
    return _board_result(profile_id, r and r.ok)


@app.route("/profiles/<profile_id>/apps/api/group/<group_id>/limits", methods=["POST"])
@require_login
def board_limits(profile_id, group_id):
    """Daily limit per weekday: {"days": {"0": "1:30", ...}} — empty = no limit, 0 = blocked."""
    days_in = (request.get_json(silent=True) or {}).get("days", {})
    limits = []
    try:
        for dow in range(7):
            mins = parse_hm(str(days_in.get(str(dow), "")))
            if mins is not None:
                limits.append({"day_of_week": dow, "allowed_minutes": mins})
    except ValueError:
        return _board_result(profile_id, False, error=t("flash.app_limits_invalid"))
    r = api("PUT", f"/profiles/{profile_id}/app-group-limits/{group_id}", json={"limits": limits})
    return _board_result(profile_id, r and r.ok)


@app.route("/profiles/<profile_id>/apps/api/group/<group_id>/extra", methods=["POST"])
@require_login
def board_extra(profile_id, group_id):
    try:
        minutes = int((request.get_json(silent=True) or {}).get("minutes", 0))
    except (TypeError, ValueError):
        minutes = 0
    r = api("POST", f"/profiles/{profile_id}/app-group-adjustments", json={"group_id": group_id, "minutes": minutes})
    return _board_result(profile_id, r and r.ok)


def _back_to_board(profile_id):
    return redirect(url_for("profile_detail", profile_id=profile_id) + "#apps")


@app.route("/profiles/<profile_id>/apps/groups/<group_id>/rules/add", methods=["POST"])
@require_login
def add_app_group_rule(profile_id, group_id):
    r = api("POST", f"/profiles/{profile_id}/app-groups/{group_id}/rules",
            json={"kind": "category", "value": request.form.get("category", "")})
    if not r or not r.ok:
        flash(t("flash.group_failed"), "danger")
    return _back_to_board(profile_id)


@app.route("/profiles/<profile_id>/apps/groups/<group_id>/rules/<rule_id>/delete", methods=["POST"])
@require_login
def delete_app_group_rule(profile_id, group_id, rule_id):
    r = api("DELETE", f"/profiles/{profile_id}/app-groups/{group_id}/rules/{rule_id}")
    if not r or not r.ok:
        flash(t("flash.group_failed"), "danger")
    return _back_to_board(profile_id)


def fmt_hm(m):
    """Minutes as 'h:mm' for the limit fields ('' = no limit)."""
    if m is None:
        return ""
    return f"{m // 60}:{m % 60:02d}"


def parse_hm(s):
    """'1:30' / '90' / '' → minutes or None; raises ValueError."""
    s = (s or "").strip()
    if not s:
        return None
    if ":" in s:
        h, m = s.split(":", 1)
        h, m = int(h), int(m)
        if not 0 <= m < 60:
            raise ValueError(s)
        mins = h * 60 + m
    else:
        mins = int(s)
    if not 0 <= mins <= 1440:
        raise ValueError(s)
    return mins


@app.route("/profiles/<profile_id>/app-approval/mode", methods=["POST"])
@require_login
def app_approval_mode(profile_id):
    enabled = request.form.get("enabled") == "1"
    r = api("PUT", f"/profiles/{profile_id}/app-approvals/mode", json={"enabled": enabled})
    if r and r.ok:
        flash(t("flash.approval_on") if enabled else t("flash.approval_off"), "success")
    else:
        flash(t("flash.approval_failed"), "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id) + "#apps")


@app.route("/profiles/<profile_id>/app-approval/decide", methods=["POST"])
@require_login
def app_approval_decide(profile_id):
    body = {"app_id": request.form.get("app_id", ""), "approve": request.form.get("approve") == "1",
            "group_id": request.form.get("group_id") or None}
    r = api("POST", f"/profiles/{profile_id}/app-approvals/decision", json=body)
    if not r or not r.ok:
        flash(t("flash.approval_failed"), "danger")
    return redirect(request.form.get("next") or (url_for("profile_detail", profile_id=profile_id) + "#apps"))


@app.route("/profiles/<profile_id>/rename", methods=["POST"])
@require_login
def rename_profile(profile_id):
    name = request.form.get("display_name", "").strip()
    if name:
        api("PATCH", f"/profiles/{profile_id}", json={"display_name": name})
    return redirect(url_for("profile_detail", profile_id=profile_id))


@app.route("/profiles/<profile_id>/delete", methods=["POST"])
@require_login
def delete_profile(profile_id):
    r = api("DELETE", f"/profiles/{profile_id}")
    flash(t("flash.profile_deleted") if (r and r.ok) else t("flash.profile_delete_failed"),
          "success" if (r and r.ok) else "danger")
    return redirect(url_for("dashboard"))


@app.route("/profiles/<profile_id>/language", methods=["POST"])
@require_login
def set_profile_language(profile_id):
    lang = request.form.get("language", "en")
    if lang not in SUPPORTED_LANGS:
        lang = "en"
    r = api("PATCH", f"/profiles/{profile_id}", json={"language": lang})
    flash(t("flash.language_saved") if (r and r.ok) else t("flash.lock_failed"),
          "success" if (r and r.ok) else "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))

@app.route("/profiles/<profile_id>/lock-behavior", methods=["POST"])
@require_login
def set_lock_behavior(profile_id):
    preserve = request.form.get("preserve_tasks_on_lock") == "on"
    try:
        grace = max(0, min(60, int(request.form.get("lockout_grace_minutes", 5))))
    except (ValueError, TypeError):
        grace = 5
    r = api("PATCH", f"/profiles/{profile_id}",
            json={"preserve_tasks_on_lock": preserve, "lockout_grace_minutes": grace})
    flash(t("flash.lock_behavior_saved") if (r and r.ok) else t("flash.lock_failed"),
          "success" if (r and r.ok) else "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


def warning_rows(form):
    """The warning rows of the profile page, as typed.

    Field names carry the row's number, so an unticked box (which a browser
    doesn't send) can't shift the ticks onto other rows.
    """
    numbers = sorted(int(k.split("-", 1)[1]) for k in form
                     if k.startswith("minutes-") and k.split("-", 1)[1].isdigit())
    rows = ({"minutes": form.get(f"minutes-{n}", "").strip(),
             "enabled": form.get(f"enabled-{n}") == "on",
             "message": form.get(f"message-{n}", "").strip()} for n in numbers)
    return [row for row in rows if row["minutes"] or row["message"]]


def warnings_from_form(form):
    """The warnings to save; raises ValueError on bad minutes."""
    return [{**row, "minutes": int(row["minutes"])} for row in warning_rows(form)]


@app.route("/profiles/<profile_id>/warnings", methods=["POST"])
@require_login
def set_warnings(profile_id):
    try:
        warnings = warnings_from_form(request.form)
    except ValueError:
        error = "flash.warnings_invalid"
    else:
        r = api("PATCH", f"/profiles/{profile_id}", json={"warnings": warnings})
        if r is not None and r.ok:
            flash(t("flash.warnings_saved"), "success")
            return redirect(url_for("profile_detail", profile_id=profile_id))
        refused = r is not None and r.status_code == 400
        error = "flash.warnings_invalid" if refused else "flash.lock_failed"
    # no redirect: the page is shown again with the rows as typed
    flash(t(error), "danger")
    g.warning_draft = warning_rows(request.form)
    return profile_detail(profile_id)


def site_state(profile_id):
    """The child's web pages: restricted (blocked) and allowed (listed, not blocked)."""
    r = api("GET", f"/profiles/{profile_id}/blocked-domains")
    rows = r.json().get("blocked_domains", []) if r and r.ok else []
    return {"sites": sorted(({"id": d["id"], "domain": d["domain"], "blocked": bool(d.get("enabled"))} for d in rows),
                            key=lambda d: d["domain"])}


_DOMAIN_RE = re.compile(r"^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9-]{2,63}$")


def clean_domain(text):
    """What a parent types or pastes → a bare domain: 'https://www.TikTok.com/@x' → 'tiktok.com'.
    Subdomains are blocked with it, so 'www.' adds nothing. None if it isn't one."""
    d = (text or "").strip().lower()
    d = re.sub(r"^[a-z][a-z0-9+.-]*://", "", d)
    d = re.split(r"[/?#]", d, maxsplit=1)[0].rsplit("@", 1)[-1].split(":", 1)[0].strip(".")
    if d.startswith("www."):
        d = d[4:]
    try:
        d = d.encode("idna").decode("ascii")
    except UnicodeError:
        return None
    return d if _DOMAIN_RE.match(d) else None


def _sites_result(profile_id, ok, **extra):
    body = {"ok": bool(ok), "state": site_state(profile_id)}
    body.update(extra)
    return jsonify(body), (200 if ok else 400)


@app.route("/profiles/<profile_id>/sites/api/add", methods=["POST"])
@require_login
def sites_add(profile_id):
    body = request.get_json(silent=True) or {}
    domain, blocked = clean_domain(body.get("domain")), bool(body.get("blocked"))
    if not domain:
        return _sites_result(profile_id, False, error=t("sites.invalid"))
    existing = next((s for s in site_state(profile_id)["sites"] if s["domain"] == domain), None)
    if existing:   # already listed: just put it in this box
        r = api("PATCH", f"/profiles/{profile_id}/blocked-domains/{existing['id']}", json={"enabled": blocked})
    else:
        r = api("POST", f"/profiles/{profile_id}/blocked-domains", json={"domain": domain, "enabled": blocked})
    return _sites_result(profile_id, r and r.ok)


@app.route("/profiles/<profile_id>/sites/api/<domain_id>/set", methods=["POST"])
@require_login
def sites_set(profile_id, domain_id):
    blocked = bool((request.get_json(silent=True) or {}).get("blocked"))
    r = api("PATCH", f"/profiles/{profile_id}/blocked-domains/{domain_id}", json={"enabled": blocked})
    return _sites_result(profile_id, r and r.ok)


@app.route("/profiles/<profile_id>/sites/api/<domain_id>/delete", methods=["POST"])
@require_login
def sites_delete(profile_id, domain_id):
    r = api("DELETE", f"/profiles/{profile_id}/blocked-domains/{domain_id}")
    return _sites_result(profile_id, r and r.ok)


@app.route("/profiles/<profile_id>/schedules", methods=["POST"])
@require_login
def update_schedules(profile_id):
    entries = []
    i = 0
    while True:
        dow = request.form.get(f"dow_{i}")
        start = request.form.get(f"start_{i}")
        end = request.form.get(f"end_{i}")
        if dow is None:
            break
        if start and end:
            entries.append({"day_of_week": int(dow), "start_time": start, "end_time": end})
        i += 1
    r = api("PUT", f"/profiles/{profile_id}/schedules", json={"schedules": entries})
    flash(t("flash.schedules_saved", version=r.json().get('config_version', '?')) if (r and r.ok)
          else t("flash.schedules_failed"), "success" if (r and r.ok) else "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


@app.route("/profiles/<profile_id>/limits", methods=["POST"])
@require_login
def update_limits(profile_id):
    limits = []
    for dow in range(7):
        val = request.form.get(f"limit_{dow}", "").strip()
        if val:
            try:
                limits.append({"day_of_week": dow, "allowed_minutes": int(val)})
            except ValueError:
                pass
    r = api("PUT", f"/profiles/{profile_id}/daily-limits", json={"limits": limits})
    flash(t("flash.limits_saved", version=r.json().get('config_version', '?')) if (r and r.ok)
          else t("flash.limits_failed"), "success" if (r and r.ok) else "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


@app.route("/profiles/<profile_id>/adjust", methods=["POST"])
@require_login
def add_adjustment(profile_id):
    # no date: the server takes the day on the child's computer
    target = request.form.get("target_date") or None
    minutes = request.form.get("minutes", "0")
    reason = request.form.get("reason", "").strip() or None
    try:
        minutes = int(minutes)
    except ValueError:
        flash(t("flash.invalid_minutes"), "warning")
        return redirect(url_for("profile_detail", profile_id=profile_id))
    body = {"adjustment_minutes": minutes, "reason": reason,
            # the preview's "move the allowed hours" box, ticked unless the parent unticked it
            "extend_window": request.form.get("extend_window", "1") == "1"}
    if target:
        body["target_date"] = target
    r = api("POST", f"/profiles/{profile_id}/adjustments", json=body)
    if r and r.ok:
        until = r.json().get("window_ends_at")
        flash(t("flash.adjustment_added") + (" " + t("flash.allowed_until", time=until) if until else ""), "success")
    else:
        flash(t("flash.adjustment_failed", error=r.json() if r else 'no response'), "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


@app.route("/profiles/<profile_id>/extra-preview")
@require_login
def extra_preview(profile_id):
    r = api("GET", f"/profiles/{profile_id}/extra-preview", params={"minutes": request.args.get("minutes", 0, type=int)})
    return jsonify(r.json() if r is not None and r.ok else {"scheduled": False})


# Parent pass (#43): no limits for a number of minutes of use, from now.
@app.route("/profiles/<profile_id>/pass", methods=["POST"])
@require_login
def give_pass(profile_id):
    minutes = request.form.get("minutes", type=int) or 0
    r = api("POST", f"/profiles/{profile_id}/pass", json={"minutes": minutes}) if 0 < minutes <= 1440 else None
    if r is not None and r.ok:
        flash(t("flash.pass_given", n=minutes), "success")
    else:
        flash(t("flash.pass_failed"), "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


@app.route("/profiles/<profile_id>/pass/end", methods=["POST"])
@require_login
def end_pass(profile_id):
    r = api("DELETE", f"/profiles/{profile_id}/pass")
    ok = r is not None and r.ok
    flash(t("flash.pass_ended" if ok else "flash.pass_failed"), "success" if ok else "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


@app.route("/time-requests/<request_id>/decide", methods=["POST"])
@require_login
def decide_time_request(request_id):
    action = request.form.get("action", "")
    body = {"action": action}
    if action != "decline":
        body["minutes"] = request.form.get("minutes", type=int)
    r = api("POST", f"/time-requests/{request_id}/decide", json=body)
    if r is not None and r.ok:
        done = r.json()
        if action == "decline":
            flash(t("flash.request_declined"), "success")
        elif action == "pass":
            flash(t("flash.pass_given", n=done.get("minutes")), "success")
        else:
            until = done.get("window_ends_at")
            flash(t("flash.request_added", n=done.get("minutes")) + (" " + t("flash.allowed_until", time=until) if until else ""), "success")
    else:
        code = _error_code(r) if r is not None else None
        key = {"not_waiting": "flash.request_gone", "group_no_time": "flash.request_group_no_time"}.get(code, "flash.request_failed")
        flash(t(key), "warning")
    back = request.form.get("next", "")
    # only back to a page of ours
    return redirect(back if back.startswith("/") and not back.startswith("//") else url_for("dashboard"))


@app.route("/profiles/<profile_id>/notify", methods=["POST"])
@require_login
def notify_profile(profile_id):
    message = request.form.get("message", "").strip()
    if not message:
        flash(t("flash.message_empty"), "warning")
        return redirect(url_for("profile_detail", profile_id=profile_id))
    r = api("POST", f"/profiles/{profile_id}/notify", json={"body": message})
    if r and r.ok:
        flash(t("flash.message_sent"), "success")
    else:
        flash(t("flash.message_failed"), "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


# A parent's lock (#28): independent of time — lock "today" (until midnight) or
# "until_unlocked"; unlock gives back exactly the time there was.
@app.route("/profiles/<profile_id>/lock", methods=["POST"])
@require_login
def lock_profile(profile_id):
    mode = request.form.get("mode", "today")
    r = api("POST", f"/profiles/{profile_id}/lock", json={"mode": mode})
    if r is not None and r.ok:
        flash(t("flash.parent_locked_today" if mode == "today" else "flash.parent_locked"), "success")
    else:
        flash(t("flash.lock_failed"), "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


@app.route("/profiles/<profile_id>/unlock", methods=["POST"])
@require_login
def unlock_profile(profile_id):
    r = api("POST", f"/profiles/{profile_id}/unlock")
    flash(t("flash.parent_unlocked") if (r is not None and r.ok) else t("flash.lock_failed"),
          "success" if (r is not None and r.ok) else "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


# Time-based "zero out today" lock, kept for the mobile app (it still calls it).
@app.route("/profiles/<profile_id>/lock-now", methods=["POST"])
@require_login
def lock_now(profile_id):
    r = api("POST", f"/profiles/{profile_id}/lock-now")
    flash(t("flash.locked") if (r and r.ok) else t("flash.lock_failed"),
          "success" if (r and r.ok) else "danger")
    return redirect(url_for("profile_detail", profile_id=profile_id))


# ── settings ──────────────────────────────────────────────────────────────────

@app.route("/settings", methods=["GET", "POST"])
@require_login
def settings():
    if request.method == "POST":
        change = {}
        if request.form.get("form") == "auto_update":
            change["auto_update_agents"] = request.form.get("auto_update") == "on"
        timezone = request.form.get("timezone", "").strip()
        if timezone:
            change["timezone"] = timezone
        if change:
            r = api("PATCH", "/settings", json=change)
            if r and r.ok:
                flash(t("flash.settings_saved"), "success")
            else:
                flash(t("flash.settings_error"), "danger")
        return redirect(url_for("settings"))
    r = api("GET", "/settings")
    current = r.json() if r and r.ok else {}
    return render_template("settings.html", settings=current, timezones=COMMON_TIMEZONES)


@app.route("/settings/password", methods=["GET", "POST"])
@require_login
def change_password():
    forced = bool(session.get("must_change_password"))
    if request.method == "POST":
        new = request.form.get("new_password", "")
        if new != request.form.get("confirm_password", ""):
            flash(t("flash.password_mismatch"), "danger")
            return redirect(url_for("change_password"))
        r = api("POST", "/auth/password", json={
            "current_password": request.form.get("current_password", ""),
            "new_password": new,
        })
        if r and r.ok:
            session.pop("must_change_password", None)
            flash(t("flash.password_changed"), "success")
            return redirect(url_for("dashboard") if forced else url_for("settings"))
        if r is not None and _error_code(r) == "wrong_password":
            flash(t("flash.wrong_password"), "danger")
        else:
            flash(t("flash.settings_error"), "danger")
        return redirect(url_for("change_password"))
    return render_template("change_password.html", forced=forced)


# ── users ─────────────────────────────────────────────────────────────────────
# Multiple admin accounts, all equal: any admin can manage the others.
# Passwords set here are temporary — the server makes the account holder
# replace them on first login.

@app.route("/settings/users")
@require_login
def manage_users():
    r = api("GET", "/auth/me")
    me = r.json() if r and r.ok else {}
    r = api("GET", "/users")
    users = r.json().get("users", []) if r and r.ok else []
    return render_template("manage_users.html", me=me, users=users)


@app.route("/settings/users/create", methods=["POST"])
@require_login
def create_user():
    username = request.form.get("username", "").strip()
    password = request.form.get("password", "")
    if username and password:
        r = api("POST", "/users", json={"username": username, "password": password})
        if r and r.status_code == 201:
            flash(t("flash.user_created"), "success")
        elif r and r.status_code == 409:
            flash(t("flash.username_taken"), "danger")
        else:
            flash(t("flash.settings_error"), "danger")
    return redirect(url_for("manage_users"))


@app.route("/settings/users/<user_id>/reset-password", methods=["POST"])
@require_login
def reset_user_password(user_id):
    password = request.form.get("password", "")
    if password:
        r = api("POST", f"/users/{user_id}/reset-password", json={"password": password})
        flash(t("flash.password_reset") if (r and r.ok) else t("flash.settings_error"),
              "success" if (r and r.ok) else "danger")
    return redirect(url_for("manage_users"))


@app.route("/settings/users/<user_id>/delete", methods=["POST"])
@require_login
def delete_user(user_id):
    r = api("DELETE", f"/users/{user_id}")
    if r and r.ok:
        flash(t("flash.user_deleted"), "success")
    elif r and r.status_code == 409:
        code = r.json().get("code") if r else None
        flash(t("flash.cannot_delete_self") if code == "self_delete" else t("flash.last_admin_error"),
              "danger")
    else:
        flash(t("flash.settings_error"), "danger")
    return redirect(url_for("manage_users"))


# ── run ───────────────────────────────────────────────────────────────────────

if __name__ == "__main__":
    port = int(os.environ.get("UI_PORT", 5000))
    app.run(host="0.0.0.0", port=port, debug=True)

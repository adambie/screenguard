"""Tests for the web UI's own logic (#60: setup choices and the Settings page).

Run: cd webui && uv run --with flask --with requests --with pytest pytest -q
The server API is replaced by a fake that records the calls.
"""
import json
import pathlib

import pytest

import app as webui


class FakeResponse:
    def __init__(self, status_code=200, body=None):
        self.status_code = status_code
        self._body = body if body is not None else {}
        self.ok = 200 <= status_code < 300

    def json(self):
        return self._body


@pytest.fixture
def calls(monkeypatch):
    recorded = []
    replies = {
        ("GET", "/auth/status"): FakeResponse(200, {"setup_needed": True}),
        ("POST", "/auth/setup"): FakeResponse(201, {"message": "Admin account created"}),
        ("GET", "/settings"): FakeResponse(200, {"timezone": "Europe/Warsaw", "auto_update_agents": True}),
        ("PATCH", "/settings"): FakeResponse(200, {}),
        ("GET", "/profiles/p1"): FakeResponse(200, {"profile": {"id": "p1", "display_name": "Kid", "language": "en"}}),
    }

    def fake_api(method, path, **kwargs):
        recorded.append((method, path, kwargs.get("json")))
        return replies.get((method, path), FakeResponse(200, {}))

    monkeypatch.setattr(webui, "api", fake_api)
    return recorded


@pytest.fixture
def client():
    webui.app.config["TESTING"] = True
    with webui.app.test_client() as c:
        yield c


def logged_in(client):
    with client.session_transaction() as s:
        s["token"] = "t"
        s["username"] = "mom"


def test_setup_page_asks_about_agent_updates(client, calls):
    html = client.get("/login").get_data(as_text=True)
    assert 'name="auto_update" id="auto_update_on" value="on" required' in html
    assert 'name="auto_update" id="auto_update_off" value="off" required' in html
    assert 'id="setup_timezone"' in html


@pytest.mark.parametrize("choice,expected", [("on", True), ("off", False)])
def test_setup_sends_the_choice_and_the_browsers_timezone(client, calls, choice, expected):
    client.post("/login", data={
        "action": "setup", "username": "mom", "password": "pw",
        "auto_update": choice, "timezone": "Europe/Warsaw",
    })
    body = next(b for m, p, b in calls if (m, p) == ("POST", "/auth/setup"))
    assert body == {"username": "mom", "password": "pw",
                    "auto_update_agents": expected, "timezone": "Europe/Warsaw"}


def test_setup_without_a_timezone_leaves_it_to_the_server(client, calls):
    client.post("/login", data={"action": "setup", "username": "mom", "password": "pw", "auto_update": "off"})
    body = next(b for m, p, b in calls if (m, p) == ("POST", "/auth/setup"))
    assert "timezone" not in body


def test_settings_page_shows_the_current_values(client, calls):
    logged_in(client)
    html = client.get("/settings").get_data(as_text=True)
    assert ("GET", "/settings", None) in calls
    assert 'id="auto-update-toggle"\n                   checked' in html
    assert '<option value="Europe/Warsaw" selected>' in html


@pytest.mark.parametrize("form,expected", [
    ({"form": "auto_update", "auto_update": "on"}, {"auto_update_agents": True}),
    ({"form": "auto_update"}, {"auto_update_agents": False}),  # switch off: no field sent
    ({"timezone": "Asia/Tokyo"}, {"timezone": "Asia/Tokyo"}),
])
def test_settings_changes_go_to_the_settings_endpoint(client, calls, form, expected):
    logged_in(client)
    client.post("/settings", data=form)
    assert ("PATCH", "/settings", expected) in calls
    assert not any(p == "/auth/me" for _, p, _ in calls)


def test_every_language_has_the_new_texts():
    keys = [
        "login.updates_label", "login.updates_auto", "login.updates_manual", "login.updates_hint",
        "settings.card_updates", "settings.auto_update", "settings.auto_update_hint",
        "settings.server_version", "update.available", "update.agents_wait", "update.how",
        "agent.confirm_update_server_old",
        "profile.card_warnings", "profile.warnings_hint", "profile.warning_minutes",
        "profile.warning_show_message", "profile.warning_message", "profile.warning_add",
        "profile.warning_remove", "profile.btn_save_warnings",
        "flash.warnings_saved", "flash.warnings_invalid",
    ]
    folder = pathlib.Path(__file__).parent / "translations"
    for path in sorted(folder.glob("*.json")):
        texts = json.loads(path.read_text(encoding="utf-8"))
        missing = [k for k in keys if not texts.get(k)]
        assert not missing, f"{path.name}: {missing}"


# ── the server upgrade notice ────────────────────────────────────────────────

def server(monkeypatch, latest="0.10.36", outdated=True, auto_update=False, updates_server=False):
    """A server at 0.10.35 that knows of `latest`, with one outdated agent."""
    replies = {
        "/version": {"version": "0.10.35", "latest": latest, "update_available": outdated},
        "/settings": {"timezone": "UTC", "auto_update_agents": auto_update},
        "/agents/a1": {"id": "a1", "hostname": "kid-pc", "status": "paired", "online": True,
                       "agent_version": "0.10.30", "upgradeable": True, "updates_server": updates_server},
    }
    monkeypatch.setattr(webui, "api", lambda method, path, **kw: FakeResponse(200, replies.get(path, {})))


def page(client, path):
    logged_in(client)
    return client.get(path).get_data(as_text=True)


@pytest.mark.parametrize("path", ["/agents", "/settings", "/dashboard"])
def test_every_page_tells_the_admin_about_a_newer_server(client, monkeypatch, path):
    server(monkeypatch)
    html = page(client, path)
    assert 'id="sg-server-update"' in html
    assert "ScreenGuard 0.10.36 is available. This server runs 0.10.35." in html
    assert webui.UPDATE_DOCS_URL in html
    assert "Agent updates on other computers wait" not in html  # auto-update is off


def test_the_notice_says_that_automatic_updates_wait(client, monkeypatch):
    server(monkeypatch, auto_update=True)
    assert "Agent updates on other computers wait" in page(client, "/agents")


def test_a_current_server_shows_only_its_version(client, monkeypatch):
    server(monkeypatch, latest="0.10.35", outdated=False)
    html = page(client, "/settings")
    assert 'id="sg-server-update"' not in html
    assert "Server version: <strong>0.10.35</strong>" in html
    assert "is available" not in html


def test_an_older_server_without_the_fields_shows_no_notice(client, monkeypatch):
    monkeypatch.setattr(webui, "api", lambda method, path, **kw:
                        FakeResponse(200, {"version": "0.10.35"} if path == "/version" else {}))
    assert 'id="sg-server-update"' not in page(client, "/agents")


def test_no_notice_before_logging_in(client, monkeypatch):
    server(monkeypatch)
    assert 'id="sg-server-update"' not in client.get("/login").get_data(as_text=True)


@pytest.mark.parametrize("outdated,updates_server,warns", [
    (True, False, True),
    (True, True, False),   # updating this one updates the server too
    (False, False, False),
])
def test_the_update_button_warns_when_the_agent_would_get_ahead(client, monkeypatch, outdated, updates_server, warns):
    server(monkeypatch, outdated=outdated, updates_server=updates_server)
    html = page(client, "/agents/a1")
    assert "Update agent</button>" in html
    assert ("would end up newer than the server" in html) == warns


# ── extra time, parent pass, requests (#23, #43) ─────────────────────────────

@pytest.fixture
def parent(client):
    logged_in(client)
    return client


def test_extra_time_leaves_the_day_to_the_server_and_passes_the_hours_choice(calls, parent):
    parent.post("/profiles/p1/adjust", data={"minutes": "30", "extend_window": "0"})
    assert ("POST", "/profiles/p1/adjustments",
            {"adjustment_minutes": 30, "reason": None, "extend_window": False}) in calls


def test_pass_is_given_and_ended(calls, parent):
    parent.post("/profiles/p1/pass", data={"minutes": "15"})
    parent.post("/profiles/p1/pass/end")
    parent.post("/profiles/p1/pass", data={"minutes": "0"})
    assert [c for c in calls if c[1] == "/profiles/p1/pass"] == [
        ("POST", "/profiles/p1/pass", {"minutes": 15}), ("DELETE", "/profiles/p1/pass", None)]


def test_answering_a_request_returns_only_to_our_own_pages(calls, parent):
    r = parent.post("/time-requests/r1/decide", data={"action": "extra", "minutes": "20", "next": "/profiles/p1"})
    assert r.headers["Location"] == "/profiles/p1"
    r = parent.post("/time-requests/r1/decide", data={"action": "decline", "next": "//example.com"})
    assert r.headers["Location"] == "/dashboard"
    assert ("POST", "/time-requests/r1/decide", {"action": "extra", "minutes": 20}) in calls
    assert ("POST", "/time-requests/r1/decide", {"action": "decline"}) in calls


def test_every_language_has_the_same_texts():
    keys = {lang: set(webui._TRANSLATIONS[lang]) for lang in webui.SUPPORTED_LANGS}
    new = {k for k in keys["en"] if k.split(".")[0] in ("pass", "extra", "requests")}
    assert new
    for lang, have in keys.items():
        assert new <= have, lang


# ── screen time warnings ─────────────────────────────────────────────────────

def save_warnings(client, form):
    logged_in(client)
    return client.post("/profiles/p1/warnings", data=form)


def test_saving_warnings_sends_every_row(client, calls):
    save_warnings(client, {
        "minutes-0": "15", "message-0": "",
        "minutes-3": "2", "enabled-3": "on", "message-3": "Save all work now!",
        "minutes-4": "", "message-4": "",
    })
    assert ("PATCH", "/profiles/p1", {"warnings": [
        {"minutes": 15, "enabled": False, "message": ""},
        {"minutes": 2, "enabled": True, "message": "Save all work now!"},
    ]}) in calls


def test_removing_every_warning_sends_an_empty_list(client, calls):
    save_warnings(client, {})
    assert ("PATCH", "/profiles/p1", {"warnings": []}) in calls


@pytest.mark.parametrize("minutes", ["abc", "1.5", ""])
def test_a_bad_minutes_value_saves_nothing(client, calls, minutes):
    save_warnings(client, {"minutes-0": minutes, "message-0": "text"})
    assert not any(method == "PATCH" for method, _, _ in calls)


def profile_page(client, monkeypatch, **extra):
    reply = {"profile": {"id": "p1", "display_name": "Kid", "language": "en"}, **extra}
    monkeypatch.setattr(webui, "api", lambda method, path, **kw: FakeResponse(
        200, reply if path == "/profiles/p1" else {}))
    logged_in(client)
    response = client.get("/profiles/p1")
    assert response.status_code == 200
    return response.get_data(as_text=True)


def test_the_card_shows_each_warning_with_its_message_escaped(client, monkeypatch):
    html = profile_page(client, monkeypatch,
                        warnings=[{"minutes": 2, "enabled": True, "message": '<b>"x"</b>'}])
    assert 'action="/profiles/p1/warnings"' in html
    assert 'name="minutes-0" min="1" max="120" value="2"' in html
    assert 'name="enabled-0" checked' in html
    assert "<b>" not in html.split('id="warningRows"')[1].split("</form>")[0]
    assert "&lt;b&gt;" in html


def test_the_card_is_hidden_when_the_server_has_no_warnings(client, monkeypatch):
    assert "/profiles/p1/warnings" not in profile_page(client, monkeypatch)


@pytest.mark.parametrize("second_minutes", ["5", "abc"])  # refused by the server / by the page
def test_a_refused_save_keeps_what_was_typed(client, monkeypatch, second_minutes):
    def fake_api(method, path, **kwargs):
        if method == "PATCH":
            return FakeResponse(400, {"error": "each warning needs its own time"})
        profile = {"profile": {"id": "p1", "display_name": "Kid", "language": "en"},
                   "warnings": [{"minutes": 15, "enabled": False, "message": ""}]}
        return FakeResponse(200, profile if path == "/profiles/p1" else {})

    monkeypatch.setattr(webui, "api", fake_api)
    response = save_warnings(client, {
        "minutes-0": "5", "enabled-0": "on", "message-0": "Wrap up now",
        "minutes-1": second_minutes, "message-1": "Unticked but typed",
    })

    assert response.status_code == 200
    html = response.get_data(as_text=True)
    assert 'value="Wrap up now"' in html and 'value="Unticked but typed"' in html
    assert 'name="enabled-0" checked' in html and 'name="enabled-1" checked' not in html
    assert "Could not save" in html

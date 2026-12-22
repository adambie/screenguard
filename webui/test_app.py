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
    ]
    folder = pathlib.Path(__file__).parent / "translations"
    for path in sorted(folder.glob("*.json")):
        texts = json.loads(path.read_text(encoding="utf-8"))
        missing = [k for k in keys if not texts.get(k)]
        assert not missing, f"{path.name}: {missing}"

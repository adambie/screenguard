pub fn notif_lock_title(lang: &str) -> &'static str {
    match lang {
        "es" => "Tiempo de pantalla agotado",
        "fr" => "Temps d'écran épuisé",
        "de" => "Bildschirmzeit abgelaufen",
        "pt" => "Tempo de ecrã esgotado",
        "pl" => "Czas ekranu minął",
        "hu" => "Lejárt a képernyőidő",
        _    => "Screen time ended",
    }
}

/// Title of the courtesy notification before a parent's lock (#28) — it is not
/// about time running out.
pub fn notif_parent_lock_title(lang: &str) -> &'static str {
    match lang {
        "es" => "Bloqueado por un padre o una madre",
        "fr" => "Verrouillé par un parent",
        "de" => "Von einem Elternteil gesperrt",
        "pt" => "Bloqueado por um encarregado",
        "pl" => "Zablokowane przez rodzica",
        "hu" => "Szülői zárolás",
        _    => "Locked by a parent",
    }
}

pub fn notif_lock_body(lang: &str) -> &'static str {
    match lang {
        "es" => "La pantalla se bloqueará en 4 segundos.",
        "fr" => "L'écran sera verrouillé dans 4 secondes.",
        "de" => "Der Bildschirm wird in 4 Sekunden gesperrt.",
        "pt" => "O ecrã será bloqueado em 4 segundos.",
        "pl" => "Ekran zostanie zablokowany za 4 sekundy.",
        "hu" => "A képernyő 4 másodperc múlva zárolódik.",
        _    => "Your screen will be locked in 4 seconds.",
    }
}

/// Shown by the login screen and screen lock (#40). Keep it free of quotes and
/// backslashes: the login script cuts it out of busctl's JSON.
pub fn login_refused_no_time(lang: &str) -> &'static str {
    match lang {
        "es" => "No te queda tiempo de pantalla ahora.",
        "fr" => "Tu n’as plus de temps d’écran pour le moment.",
        "de" => "Gerade ist keine Bildschirmzeit mehr übrig.",
        "pt" => "Não tens tempo de ecrã agora.",
        "pl" => "Nie masz teraz czasu ekranu.",
        "hu" => "Most nincs képernyőidőd.",
        _    => "No screen time left right now.",
    }
}

pub fn login_refused_parent_lock(lang: &str) -> &'static str {
    match lang {
        "es" => "Este equipo está bloqueado por tus padres.",
        "fr" => "Tes parents ont verrouillé cet ordinateur.",
        "de" => "Deine Eltern haben diesen Computer gesperrt.",
        "pt" => "Os teus pais bloquearam este computador.",
        "pl" => "Rodzice zablokowali ten komputer.",
        "hu" => "A szüleid zárolták ezt a számítógépet.",
        _    => "Your parents locked this computer.",
    }
}

/// Before a user without a password is signed out (#40).
pub fn notif_sign_out_body(lang: &str, seconds: u64) -> String {
    if seconds < 60 {
        return match lang {
            "es" => format!("Tu sesión se cerrará en {seconds} segundos. Guarda ahora."),
            "fr" => format!("Ta session sera fermée dans {seconds} secondes. Enregistre maintenant."),
            "de" => format!("Du wirst in {seconds} Sekunden abgemeldet. Speichere jetzt."),
            "pt" => format!("A tua sessão termina em {seconds} segundos. Guarda já."),
            "pl" => format!("Wylogowanie za {seconds} s. Zapisz teraz pracę."),
            "hu" => format!("{seconds} másodperc múlva kijelentkeztetünk. Mentsd el most a munkát."),
            _    => format!("You will be signed out in {seconds} seconds. Save your work now."),
        };
    }
    let minutes = seconds.div_ceil(60) as i32;
    let mins = plural_mins(lang, minutes);
    match lang {
        "es" => format!("Tu sesión se cerrará en {minutes} {mins}. Guarda tu partida o tu trabajo."),
        "fr" => format!("Ta session sera fermée dans {minutes} {mins}. Enregistre ta partie ou ton travail."),
        "de" => format!("Du wirst in {minutes} {mins} abgemeldet. Speichere dein Spiel oder deine Arbeit."),
        "pt" => format!("A tua sessão termina em {minutes} {mins}. Guarda o teu jogo ou trabalho."),
        "pl" => {
            // "za 1 minutę", not "za 1 minuta"
            let mins = if minutes == 1 { "minutę" } else { mins };
            format!("Wylogowanie za {minutes} {mins}. Zapisz grę lub pracę.")
        }
        "hu" => format!("{minutes} {mins} múlva kijelentkeztetünk. Mentsd el a játékot vagy a munkát."),
        _    => format!("You will be signed out in {minutes} {mins}. Save your game or work."),
    }
}

pub fn notif_warning_title(lang: &str) -> &'static str {
    match lang {
        "es" => "Tiempo de pantalla",
        "fr" => "Temps d'écran",
        "de" => "Bildschirmzeit",
        "pt" => "Tempo de ecrã",
        "pl" => "Czas ekranu",
        "hu" => "Képernyőidő",
        _    => "Screen time",
    }
}

pub fn notif_warning_body(lang: &str, remaining: i32) -> String {
    let mins = plural_mins(lang, remaining);
    match lang {
        "es" => format!("Quedan {remaining} {mins} de pantalla."),
        "fr" => format!("Il reste {remaining} {mins} de temps d'écran."),
        "de" => format!("Noch {remaining} {mins} Bildschirmzeit."),
        "pt" => format!("Restam {remaining} {mins} de ecrã."),
        "pl" => format!("Pozostało {remaining} {mins} czasu ekranu."),
        "hu" => format!("Még {remaining} {mins} képernyőidő maradt."),
        _    => format!("{remaining} {mins} of screen time remaining."),
    }
}

pub fn notif_schedule_title(lang: &str) -> &'static str {
    match lang {
        "es" => "Tiempo de pantalla",
        "fr" => "Temps d'écran",
        "de" => "Bildschirmzeit",
        "pt" => "Tempo de ecrã",
        "pl" => "Czas ekranu",
        "hu" => "Képernyőidő",
        _    => "Screen time",
    }
}

pub fn notif_schedule_updated(lang: &str) -> &'static str {
    match lang {
        "es" => "El horario de pantalla ha sido actualizado.",
        "fr" => "L'horaire de temps d'écran a été mis à jour.",
        "de" => "Dein Bildschirmzeitplan wurde aktualisiert.",
        "pt" => "O horário de ecrã foi atualizado.",
        "pl" => "Harmonogram czasu ekranu został zaktualizowany.",
        "hu" => "Módosult az engedélyezett képernyőidő-beosztásod.",
        _    => "Your allowed screen time schedule has been changed.",
    }
}

pub fn notif_added_body(lang: &str, delta: i32, remaining: i32, reason: Option<&str>) -> String {
    let mins = plural_mins(lang, remaining);
    let base = match lang {
        "es" => format!("+{delta} min. Quedan {remaining} {mins}."),
        "fr" => format!("+{delta} min. Il reste {remaining} {mins}."),
        "de" => format!("+{delta} min. Noch {remaining} {mins}."),
        "pt" => format!("+{delta} min. Restam {remaining} {mins}."),
        "pl" => format!("+{delta} min. Pozostało {remaining} {mins}."),
        "hu" => format!("+{delta} perc. Még {remaining} {mins} maradt."),
        _    => format!("+{delta} min added. {remaining} {mins} remaining."),
    };
    match reason {
        Some(r) if !r.is_empty() => format!("{base} ({r})"),
        _ => base,
    }
}

pub fn notif_reduced_body(lang: &str, removed: i32, remaining: i32, reason: Option<&str>) -> String {
    let mins = plural_mins(lang, remaining);
    let base = match lang {
        "es" => format!("−{removed} min. Quedan {remaining} {mins}."),
        "fr" => format!("−{removed} min. Il reste {remaining} {mins}."),
        "de" => format!("−{removed} min. Noch {remaining} {mins}."),
        "pt" => format!("−{removed} min. Restam {remaining} {mins}."),
        "pl" => format!("−{removed} min. Pozostało {remaining} {mins}."),
        "hu" => format!("−{removed} perc. Még {remaining} {mins} maradt."),
        _    => format!("−{removed} min removed. {remaining} {mins} remaining."),
    };
    match reason {
        Some(r) if !r.is_empty() => format!("{base} ({r})"),
        _ => base,
    }
}

#[allow(dead_code)]
pub fn notif_message_title(lang: &str) -> &'static str {
    match lang {
        "es" => "Mensaje del administrador",
        "fr" => "Message de l'administrateur",
        "de" => "Nachricht vom Administrator",
        "pt" => "Mensagem do administrador",
        "pl" => "Wiadomość od administratora",
        "hu" => "Üzenet a rendszergazdától",
        _    => "Message from administrator",
    }
}

fn plural_mins(lang: &str, n: i32) -> &'static str {
    match lang {
        "hu" => "perc",
        "pl" => {
            if n == 1 { "minuta" }
            else if (2..=4).contains(&(n.abs() % 10)) && !(11..=14).contains(&(n.abs() % 100)) { "minuty" }
            else { "minut" }
        }
        "es" | "pt" => if n == 1 { "minuto" } else { "minutos" },
        "fr" => if n <= 1 { "minute" } else { "minutes" },
        "de" => if n == 1 { "Minute" } else { "Minuten" },
        _ => if n == 1 { "minute" } else { "minutes" },
    }
}

/// Name of an app group: predefined groups in the child's language unless the
/// parent renamed them.
pub fn group_name(builtin: Option<&str>, name: &str, lang: &str) -> String {
    let localized = match (builtin, name) {
        (Some("games"), "Games") => match lang {
            "es" => "Juegos",
            "fr" => "Jeux",
            "de" => "Spiele",
            "pt" => "Jogos",
            "pl" => "Gry",
            "hu" => "Játékok",
            _ => "Games",
        },
        (Some("browsers"), "Web browsers") => match lang {
            "es" => "Navegadores web",
            "fr" => "Navigateurs web",
            "de" => "Webbrowser",
            "pt" => "Navegadores web",
            "pl" => "Przeglądarki",
            "hu" => "Webböngészők",
            _ => "Web browsers",
        },
        (Some("tools"), "Tools") => match lang {
            "es" => "Herramientas",
            "fr" => "Outils",
            "de" => "Werkzeuge",
            "pt" => "Ferramentas",
            "pl" => "Narzędzia",
            "hu" => "Eszközök",
            _ => "Tools",
        },
        (Some("blocked"), "Blocked") => match lang {
            "es" => "Bloqueadas",
            "fr" => "Bloquées",
            "de" => "Gesperrt",
            "pt" => "Bloqueadas",
            "pl" => "Zablokowane",
            "hu" => "Tiltott",
            _ => "Blocked",
        },
        (Some("system"), "System") => match lang {
            "es" => "Sistema",
            "fr" => "Système",
            "de" => "System",
            "pt" => "Sistema",
            "pl" => "System",
            "hu" => "Rendszer",
            _ => "System",
        },
        _ => return name.to_string(),
    };
    localized.to_string()
}

/// "Games: 5 minutes left today"
pub fn notif_group_warning_body(lang: &str, remaining: i32) -> String {
    let mins = plural_mins(lang, remaining);
    match lang {
        "es" => format!("Quedan {remaining} {mins} por hoy."),
        "fr" => format!("Il reste {remaining} {mins} aujourd'hui."),
        "de" => format!("Heute noch {remaining} {mins}."),
        "pt" => format!("Restam {remaining} {mins} por hoje."),
        "pl" => format!("Na dziś zostało {remaining} {mins}."),
        "hu" => format!("Mára még {remaining} {mins} maradt."),
        _ => format!("{remaining} {mins} left today."),
    }
}

/// Title for app-group notifications: "Games: time is up"
pub fn notif_group_time_up_title(lang: &str, group: &str) -> String {
    match lang {
        "es" => format!("{group}: se acabó el tiempo"),
        "fr" => format!("{group} : temps écoulé"),
        "de" => format!("{group}: Zeit ist um"),
        "pt" => format!("{group}: o tempo acabou"),
        "pl" => format!("{group}: czas minął"),
        "hu" => format!("{group}: lejárt az idő"),
        _ => format!("{group}: time is up"),
    }
}

/// "Dota 2 will close in 10 seconds."
pub fn notif_app_closing_body(lang: &str, app: &str, secs: u64) -> String {
    match lang {
        "es" => format!("{app} se cerrará en {secs} segundos."),
        "fr" => format!("{app} va se fermer dans {secs} secondes."),
        "de" => format!("{app} wird in {secs} Sekunden geschlossen."),
        "pt" => format!("{app} vai fechar dentro de {secs} segundos."),
        "pl" => format!("Aplikacja {app} zostanie zamknięta za {secs} s."),
        "hu" => format!("{app} {secs} másodperc múlva bezárul."),
        _ => format!("{app} will close in {secs} seconds."),
    }
}

/// Title when a group is blocked for the day: "Games: not allowed today"
pub fn notif_group_blocked_title(lang: &str, group: &str) -> String {
    match lang {
        "es" => format!("{group}: no permitido hoy"),
        "fr" => format!("{group} : pas autorisé aujourd'hui"),
        "de" => format!("{group}: heute nicht erlaubt"),
        "pt" => format!("{group}: não permitido hoje"),
        "pl" => format!("{group}: dziś niedozwolone"),
        "hu" => format!("{group}: ma nem engedélyezett"),
        _ => format!("{group}: not allowed today"),
    }
}

/// "Dota 2 was closed."
pub fn notif_app_closed_body(lang: &str, app: &str) -> String {
    match lang {
        "es" => format!("{app} se ha cerrado."),
        "fr" => format!("{app} a été fermée."),
        "de" => format!("{app} wurde geschlossen."),
        "pt" => format!("{app} foi fechada."),
        "pl" => format!("Aplikacja {app} została zamknięta."),
        "hu" => format!("{app} bezárult."),
        _ => format!("{app} was closed."),
    }
}

/// "15 extra minutes today." (or fewer, when negative)
pub fn notif_group_extra_body(lang: &str, delta: i32) -> String {
    let n = delta.abs();
    let mins = plural_mins(lang, n);
    match (lang, delta > 0) {
        ("es", true) => format!("{n} {mins} más por hoy."),
        ("es", false) => format!("{n} {mins} menos por hoy."),
        ("fr", true) => format!("{n} {mins} de plus aujourd'hui."),
        ("fr", false) => format!("{n} {mins} de moins aujourd'hui."),
        ("de", true) => format!("Heute {n} {mins} mehr."),
        ("de", false) => format!("Heute {n} {mins} weniger."),
        ("pt", true) => format!("Mais {n} {mins} por hoje."),
        ("pt", false) => format!("Menos {n} {mins} por hoje."),
        ("pl", true) => format!("Dodatkowe {n} {mins} na dziś."),
        ("pl", false) => format!("{n} {mins} mniej na dziś."),
        ("hu", true) => format!("Mára {n} perccel több időd van."),
        ("hu", false) => format!("Mára {n} perccel kevesebb időd van."),
        (_, true) => format!("{n} extra {mins} today."),
        (_, false) => format!("{n} {mins} less today."),
    }
}

/// Title when an app needs a parent's approval: "Ask a parent"
pub fn notif_app_needs_approval_title(lang: &str) -> &'static str {
    match lang {
        "es" => "Hace falta permiso",
        "fr" => "Autorisation nécessaire",
        "de" => "Erlaubnis nötig",
        "pt" => "É preciso autorização",
        "pl" => "Potrzebna zgoda",
        "hu" => "Engedély szükséges",
        _ => "Permission needed",
    }
}

/// A new app was closed; nothing was sent: "Dota 2 is new on this computer. To use it, ask your parents in the ScreenGuard window."
pub fn notif_app_needs_approval_body(lang: &str, app: &str) -> String {
    match lang {
        "es" => format!("{app} es nueva en este ordenador. Para usarla, pide permiso a tus padres en la ventana de ScreenGuard."),
        "fr" => format!("{app} est nouvelle sur cet ordinateur. Pour l'utiliser, demande à tes parents dans la fenêtre ScreenGuard."),
        "de" => format!("{app} ist neu auf diesem Computer. Um sie zu nutzen, frag deine Eltern im ScreenGuard-Fenster."),
        "pt" => format!("{app} é nova neste computador. Para a usar, pede aos teus pais na janela do ScreenGuard."),
        "pl" => format!("{app} to nowa aplikacja na tym komputerze. Aby jej używać, poproś rodziców w oknie ScreenGuard."),
        "hu" => format!("{app} új ezen a gépen. Ha használni szeretnéd, kérd meg a szüleidet a ScreenGuard ablakában."),
        _ => format!("{app} is new on this computer. To use it, ask your parents in the ScreenGuard window."),
    }
}

/// A relaunch while the parents haven't decided yet: "Still waiting for your parents to allow Firefox."
pub fn notif_app_waiting_body(lang: &str, app: &str) -> String {
    match lang {
        "es" => format!("Tus padres aún no han decidido si permiten {app}."),
        "fr" => format!("Tes parents n'ont pas encore décidé pour {app}."),
        "de" => format!("Deine Eltern haben noch nicht über {app} entschieden."),
        "pt" => format!("Os teus pais ainda não decidiram sobre {app}."),
        "pl" => format!("Rodzice jeszcze nie zdecydowali o {app}."),
        "hu" => format!("A szüleid még nem döntöttek erről: {app}."),
        _ => format!("Still waiting for your parents to allow {app}."),
    }
}

/// A parent decided to keep the app blocked: "Your parents didn't allow Firefox."
pub fn notif_app_denied_body(lang: &str, app: &str) -> String {
    match lang {
        "es" => format!("Tus padres no han permitido {app}."),
        "fr" => format!("Tes parents n'ont pas autorisé {app}."),
        "de" => format!("Deine Eltern haben {app} nicht erlaubt."),
        "pt" => format!("Os teus pais não permitiram {app}."),
        "pl" => format!("Rodzice nie zgodzili się na {app}."),
        "hu" => format!("A szüleid nem engedélyezték ezt: {app}."),
        _ => format!("Your parents didn't allow {app}."),
    }
}

/// Title when a parent said no / the app isn't allowed: "Not allowed"
pub fn notif_app_denied_title(lang: &str) -> &'static str {
    match lang {
        "es" => "No permitido",
        "fr" => "Non autorisé",
        "de" => "Nicht erlaubt",
        "pt" => "Não permitido",
        "pl" => "Niedozwolone",
        "hu" => "Nem engedélyezett",
        _ => "Not allowed",
    }
}

/// "You may use Dota 2 now."
pub fn notif_app_approved_body(lang: &str, app: &str) -> String {
    match lang {
        "es" => format!("Ya puedes usar {app}."),
        "fr" => format!("Tu peux maintenant utiliser {app}."),
        "de" => format!("Du darfst {app} jetzt benutzen."),
        "pt" => format!("Já podes usar {app}."),
        "pl" => format!("Możesz już używać {app}."),
        "hu" => format!("Most már használhatod: {app}."),
        _ => format!("You may use {app} now."),
    }
}

/// Title when a parent allowed an app: "Allowed"
pub fn notif_app_approved_title(lang: &str) -> &'static str {
    match lang {
        "es" => "Permitido",
        "fr" => "Autorisé",
        "de" => "Erlaubt",
        "pt" => "Permitido",
        "pl" => "Dozwolone",
        "hu" => "Engedélyezve",
        _ => "Allowed",
    }
}

/// The last warnings (#48) when time's up ends the session: room to save a game.
pub fn notif_warning_save_body(lang: &str, remaining: i32) -> String {
    let mins = plural_mins(lang, remaining);
    match lang {
        "es" => format!("Quedan {remaining} {mins} de pantalla. Guarda ahora tu partida o tu trabajo."),
        "fr" => format!("Il reste {remaining} {mins} de temps d'écran. Enregistre ta partie ou ton travail maintenant."),
        "de" => format!("Noch {remaining} {mins} Bildschirmzeit. Speichere jetzt dein Spiel oder deine Arbeit."),
        "pt" => format!("Restam {remaining} {mins} de ecrã. Guarda já o teu jogo ou trabalho."),
        "pl" => format!("Pozostało {remaining} {mins} czasu ekranu. Zapisz teraz grę lub pracę."),
        "hu" => format!("Még {remaining} {mins} képernyőidő maradt. Mentsd el most a játékot vagy a munkát."),
        _    => format!("{remaining} {mins} of screen time remaining. Save your game or work now."),
    }
}

/// An app group's last warnings (#48): its apps close when the time is up.
pub fn notif_group_warning_save_body(lang: &str, remaining: i32) -> String {
    let mins = plural_mins(lang, remaining);
    match lang {
        "es" => format!("Quedan {remaining} {mins} por hoy. Guarda ahora: la app se cerrará."),
        "fr" => format!("Il reste {remaining} {mins} aujourd'hui. Enregistre maintenant : l'app va se fermer."),
        "de" => format!("Heute noch {remaining} {mins}. Jetzt speichern: die App wird geschlossen."),
        "pt" => format!("Restam {remaining} {mins} por hoje. Guarda já: a app vai fechar."),
        "pl" => format!("Na dziś zostało {remaining} {mins}. Zapisz teraz: aplikacja zostanie zamknięta."),
        "hu" => format!("Mára még {remaining} {mins} maradt. Ments most: az alkalmazás bezárul."),
        _    => format!("{remaining} {mins} left today. Save now: the app will close."),
    }
}

#[cfg(test)]
mod save_body_tests {
    use super::*;

    #[test]
    fn save_bodies_in_every_language() {
        for lang in ["en", "pl", "hu", "de", "es", "fr", "pt"] {
            assert!(notif_warning_save_body(lang, 5).contains('5'), "{lang}");
            assert!(notif_group_warning_save_body(lang, 1).contains('1'), "{lang}");
        }
        assert_eq!(notif_warning_save_body("pl", 5), "Pozostało 5 minut czasu ekranu. Zapisz teraz grę lub pracę.");
        assert_eq!(notif_warning_save_body("pl", 1), "Pozostało 1 minuta czasu ekranu. Zapisz teraz grę lub pracę.");
    }
}

/// An app on the parents' block list (the predefined Blocked group): never
/// allowed, so no "today", and nothing about closing, as it never showed (#48).
pub fn notif_app_block_list_title(lang: &str, app: &str) -> String {
    match lang {
        "es" => format!("La app {app} está bloqueada"),
        "fr" => format!("L'app {app} est bloquée"),
        "de" => format!("{app} ist gesperrt"),
        "pt" => format!("A app {app} está bloqueada"),
        // "Aplikacja" / "la app": the verb then agrees whatever the app's name
        "pl" => format!("Aplikacja {app} jest zablokowana"),
        "hu" => format!("{app} le van tiltva"),
        _ => format!("{app} is blocked"),
    }
}

pub fn notif_app_block_list_body(lang: &str) -> &'static str {
    match lang {
        "es" => "Tus padres han bloqueado esta app. Puedes pedírsela en la ventana de ScreenGuard.",
        "fr" => "Tes parents ont bloqué cette app. Tu peux la leur demander dans la fenêtre ScreenGuard.",
        "de" => "Deine Eltern haben diese App gesperrt. Du kannst sie im ScreenGuard-Fenster darum bitten.",
        "pt" => "Os teus pais bloquearam esta app. Podes pedi-la na janela do ScreenGuard.",
        "pl" => "Rodzice zablokowali tę aplikację. Możesz poprosić ich o nią w oknie ScreenGuard.",
        "hu" => "A szüleid letiltották ezt az alkalmazást. A ScreenGuard ablakában megkérheted őket.",
        _ => "Your parents blocked this app. You can ask them for it in the ScreenGuard window.",
    }
}

#[cfg(test)]
mod block_list_tests {
    use super::*;

    #[test]
    fn block_list_wording() {
        assert_eq!(notif_app_block_list_title("pl", "Firefox"), "Aplikacja Firefox jest zablokowana");
        assert!(notif_app_block_list_body("pl").starts_with("Rodzice zablokowali tę aplikację."));
        assert_eq!(notif_app_block_list_title("xx", "Firefox"), "Firefox is blocked");
        assert_eq!(group_name(Some("blocked"), "Blocked", "pl"), "Zablokowane");
        // renamed by a parent: kept as typed
        assert_eq!(group_name(Some("blocked"), "Nie wolno", "pl"), "Nie wolno");
    }
}

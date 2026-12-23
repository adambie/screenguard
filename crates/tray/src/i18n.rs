pub fn tooltip_remaining(lang: &str, time: &str) -> String {
    match lang {
        "pl" => format!("{time} pozostało dziś"),
        "hu" => format!("Ma még {time} maradt"),
        "de" => format!("Noch {time} heute"),
        "es" => format!("{time} restantes hoy"),
        "fr" => format!("{time} restantes aujourd'hui"),
        "pt" => format!("{time} restantes hoje"),
        _    => format!("{time} remaining today"),
    }
}

pub fn tooltip_warning(lang: &str, time: &str) -> String {
    match lang {
        "pl" => format!("Uwaga — {time} pozostało"),
        "hu" => format!("Figyelem — még {time} maradt"),
        "de" => format!("Warnung — noch {time}"),
        "es" => format!("Aviso — {time} restantes"),
        "fr" => format!("Attention — {time} restantes"),
        "pt" => format!("Aviso — {time} restantes"),
        _    => format!("Warning — {time} remaining"),
    }
}

pub fn tooltip_locked(lang: &str) -> &'static str {
    match lang {
        "pl" => "Limit czasu ekranu osiągnięty",
        "hu" => "Elérted a képernyőidő-korlátot",
        "de" => "Bildschirmzeit-Limit erreicht",
        "es" => "Límite de tiempo de pantalla alcanzado",
        "fr" => "Limite de temps d'écran atteinte",
        "pt" => "Limite de tempo de tela atingido",
        _    => "Screen time limit reached",
    }
}

pub fn tooltip_unlimited(lang: &str) -> &'static str {
    match lang {
        "pl" => "Brak limitu czasu dziś",
        "hu" => "Ma nincs időkorlát",
        "de" => "Kein Zeitlimit heute",
        "es" => "Sin límite de tiempo hoy",
        "fr" => "Pas de limite de temps aujourd'hui",
        "pt" => "Sem limite de tempo hoje",
        _    => "No time limit today",
    }
}

pub fn tooltip_unavailable(lang: &str) -> &'static str {
    match lang {
        "pl" => "Status niedostępny",
        "hu" => "Az állapot nem érhető el",
        "de" => "Status nicht verfügbar",
        "es" => "Estado no disponible",
        "fr" => "Statut indisponible",
        "pt" => "Status indisponível",
        _    => "Status unavailable",
    }
}

/// One app group's time in the tooltip (#48), e.g. "Games: 15m left".
pub fn group_left(lang: &str, time: &str) -> String {
    match lang {
        "pl" => format!("zostało {time}"),
        "hu" => format!("még {time}"),
        "de" => format!("noch {time}"),
        "es" => format!("quedan {time}"),
        "fr" => format!("encore {time}"),
        "pt" => format!("restam {time}"),
        _    => format!("{time} left"),
    }
}

pub fn group_none_left(lang: &str) -> &'static str {
    match lang {
        "pl" => "brak czasu",
        "hu" => "elfogyott az idő",
        "de" => "keine Zeit mehr",
        "es" => "sin tiempo",
        "fr" => "plus de temps",
        "pt" => "sem tempo",
        _    => "no time left",
    }
}

pub fn menu_open_dashboard(lang: &str) -> &'static str {
    match lang {
        "pl" => "Pokaż mój czas",
        "hu" => "Időm megtekintése",
        "de" => "Meine Zeit anzeigen",
        "es" => "Ver mi tiempo",
        "fr" => "Voir mon temps",
        "pt" => "Ver o meu tempo",
        _    => "Show my time",
    }
}

/// Text beside the icon when locked (#48).
pub fn label_locked(lang: &str) -> &'static str {
    match lang {
        "pl" => "Zablokowane",
        "hu" => "Zárolva",
        "de" => "Gesperrt",
        "es" => "Bloqueado",
        "fr" => "Verrouillé",
        "pt" => "Bloqueado",
        _    => "Locked",
    }
}

/// Text beside the icon when today has no limit.
pub fn label_unlimited(lang: &str) -> &'static str {
    match lang {
        "pl" => "Bez limitu",
        "hu" => "Korlátlan",
        "de" => "Unbegrenzt",
        "es" => "Sin límite",
        "fr" => "Illimité",
        "pt" => "Sem limite",
        _    => "Unlimited",
    }
}

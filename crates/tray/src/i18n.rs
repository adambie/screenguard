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

/// "Games: 25m left" (app group with time left today).
pub fn group_remaining(lang: &str, group: &str, time: &str) -> String {
    match lang {
        "pl" => format!("{group}: zostało {time}"),
        "hu" => format!("{group}: még {time}"),
        "de" => format!("{group}: noch {time}"),
        "es" => format!("{group}: quedan {time}"),
        "fr" => format!("{group} : {time} restantes"),
        "pt" => format!("{group}: restam {time}"),
        _    => format!("{group}: {time} left"),
    }
}

pub fn group_time_up(lang: &str, group: &str) -> String {
    match lang {
        "pl" => format!("{group}: czas minął"),
        "hu" => format!("{group}: lejárt az idő"),
        "de" => format!("{group}: Zeit ist um"),
        "es" => format!("{group}: se acabó el tiempo"),
        "fr" => format!("{group} : temps écoulé"),
        "pt" => format!("{group}: o tempo acabou"),
        _    => format!("{group}: time's up"),
    }
}

pub fn group_blocked(lang: &str, group: &str) -> String {
    match lang {
        "pl" => format!("{group}: dziś niedozwolone"),
        "hu" => format!("{group}: ma nem engedélyezett"),
        "de" => format!("{group}: heute nicht erlaubt"),
        "es" => format!("{group}: no permitido hoy"),
        "fr" => format!("{group} : pas autorisé aujourd'hui"),
        "pt" => format!("{group}: não permitido hoje"),
        _    => format!("{group}: not allowed today"),
    }
}

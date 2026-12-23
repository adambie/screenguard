//! The dashboard's strings in the tray's languages. One row per key, columns
//! en, pl, hu, de, es, fr, pt, so a missing translation doesn't compile.
//! `{t}`, `{u}`, `{l}`, `{g}` and `{n}` are filled in by the caller.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum K {
    Hello,
    ScreenTimeToday,
    Left,
    LeftShort,
    UsedOf,
    UsedToday,
    UsedShort,
    NoLimitToday,
    AllowedUntil,
    Locked,
    TimesUp,
    NoTimeLeft,
    BlockedToday,
    GroupUsedOf,
    NoLimit,
    AppToday,
    ThisComputer,
    CountsTowards,
    UpdatedNow,
    UpdatedMin,
    Offline,
    OfflineHint,
    Settings,
    Back,
    CountersShown,
    Automatic,
    AutomaticHint,
    Choose,
    TotalItem,
    AppGroups,
    AppsHint,
    NoAppsYet,
    PerDay,
    TrayAndWindow,
    ShowLabel,
    OpenAtLogin,
    Theme,
    ThemeSystem,
    ThemeLight,
    ThemeDark,
    Nothing,
    WeekScreenTime,
    Last7Days,
    WeekTotal,
    DailyAverage,
    TodayShort,
    DailyLimitLine,
    GroupLimitLine,
    MostUsed,
    InGroup,
    OnlyHere,
    AllToday,
    ShowWeek,
}

const LANGS: [&str; 7] = ["en", "pl", "hu", "de", "es", "fr", "pt"];

fn row(k: K) -> [&'static str; 7] {
    use K::*;
    match k {
        Hello => ["Hi, {n}", "Cześć, {n}", "Szia, {n}", "Hallo, {n}", "Hola, {n}", "Salut, {n}", "Olá, {n}"],
        ScreenTimeToday => ["Screen time today", "Czas przed ekranem dziś", "Mai képernyőidő", "Bildschirmzeit heute", "Tiempo de pantalla hoy", "Temps d'écran aujourd'hui", "Tempo de ecrã hoje"],
        Left => ["{t} left", "Zostało {t}", "Még {t}", "Noch {t}", "Quedan {t}", "Encore {t}", "Restam {t}"],
        LeftShort => ["left", "zostało", "maradt", "übrig", "quedan", "restant", "restam"],
        UsedOf => ["Used {u} of {l}", "Wykorzystano {u} z {l}", "{u} / {l} felhasználva", "{u} von {l} genutzt", "Usado {u} de {l}", "Utilisé : {u} sur {l}", "Usado {u} de {l}"],
        UsedToday => ["Used {u} today", "Dziś {u}", "Ma {u}", "Heute {u} genutzt", "Hoy {u}", "{u} aujourd'hui", "Hoje {u}"],
        UsedShort => ["used", "dziś", "ma", "genutzt", "usado", "utilisé", "usado"],
        NoLimitToday => ["No time limit today", "Dziś bez limitu czasu", "Ma nincs időkorlát", "Heute kein Zeitlimit", "Hoy sin límite de tiempo", "Pas de limite aujourd'hui", "Hoje sem limite de tempo"],
        AllowedUntil => ["Allowed until {t}", "Dozwolone do {t}", "{t}-ig engedélyezett", "Erlaubt bis {t}", "Permitido hasta las {t}", "Autorisé jusqu'à {t}", "Permitido até às {t}"],
        Locked => ["Locked", "Zablokowane", "Zárolva", "Gesperrt", "Bloqueado", "Verrouillé", "Bloqueado"],
        TimesUp => ["Time's up for today", "Na dziś koniec czasu", "Mára lejárt az idő", "Die Zeit für heute ist um", "Se acabó el tiempo de hoy", "Plus de temps pour aujourd'hui", "Acabou o tempo de hoje"],
        NoTimeLeft => ["No time left", "Brak czasu", "Elfogyott", "Keine Zeit mehr", "Sin tiempo", "Plus de temps", "Sem tempo"],
        BlockedToday => ["Blocked today", "Dziś zablokowane", "Ma tiltva", "Heute gesperrt", "Bloqueado hoy", "Bloqué aujourd'hui", "Bloqueado hoje"],
        GroupUsedOf => ["{u} of {l} used", "{u} z {l}", "{u} / {l}", "{u} von {l} genutzt", "{u} de {l} usados", "{u} sur {l}", "{u} de {l} usados"],
        NoLimit => ["No limit today", "Dziś bez limitu", "Ma nincs korlát", "Heute ohne Limit", "Hoy sin límite", "Pas de limite aujourd'hui", "Hoje sem limite"],
        AppToday => ["{u} today", "{u} dziś", "ma {u}", "heute {u}", "{u} hoy", "{u} aujourd'hui", "{u} hoje"],
        ThisComputer => ["On this computer", "Na tym komputerze", "Ezen a gépen", "Auf diesem Computer", "En este ordenador", "Sur cet ordinateur", "Neste computador"],
        CountsTowards => ["On this computer · counts towards {g}", "Na tym komputerze · liczy się do: {g}", "Ezen a gépen · beleszámít: {g}", "Auf diesem Computer · zählt zu {g}", "En este ordenador · cuenta para {g}", "Sur cet ordinateur · compte dans {g}", "Neste computador · conta para {g}"],
        UpdatedNow => ["Updated just now", "Zaktualizowano przed chwilą", "Épp most frissült", "Gerade aktualisiert", "Actualizado ahora", "Mis à jour à l'instant", "Atualizado agora"],
        UpdatedMin => ["Updated {n} min ago", "Zaktualizowano {n} min temu", "{n} perce frissült", "Vor {n} Min. aktualisiert", "Actualizado hace {n} min", "Mis à jour il y a {n} min", "Atualizado há {n} min"],
        Offline => ["Not connected to ScreenGuard", "Brak połączenia z ScreenGuard", "Nincs kapcsolat a ScreenGuarddal", "Keine Verbindung zu ScreenGuard", "Sin conexión con ScreenGuard", "Pas de connexion à ScreenGuard", "Sem ligação ao ScreenGuard"],
        OfflineHint => ["Your time is still counted. The numbers come back once the computer reaches the server.", "Czas nadal jest liczony. Liczby wrócą, gdy komputer połączy się z serwerem.", "Az idő továbbra is számít. A számok visszatérnek, amint a gép eléri a szervert.", "Deine Zeit wird weiter gezählt. Die Zahlen kommen zurück, sobald der Computer den Server erreicht.", "Tu tiempo se sigue contando. Los números vuelven cuando el ordenador conecte con el servidor.", "Ton temps est toujours compté. Les chiffres reviennent dès que l'ordinateur joint le serveur.", "O teu tempo continua a contar. Os números voltam quando o computador chegar ao servidor."],
        Settings => ["Settings", "Ustawienia", "Beállítások", "Einstellungen", "Ajustes", "Réglages", "Definições"],
        Back => ["Back", "Wstecz", "Vissza", "Zurück", "Atrás", "Retour", "Voltar"],
        CountersShown => ["Counters shown", "Widoczne liczniki", "Megjelenített számlálók", "Angezeigte Zähler", "Contadores visibles", "Compteurs affichés", "Contadores visíveis"],
        Automatic => ["Automatic", "Automatycznie", "Automatikus", "Automatisch", "Automático", "Automatique", "Automático"],
        AutomaticHint => ["Total, plus every group with a limit today", "Suma i każda grupa z dzisiejszym limitem", "Összesen, plusz minden mai korláttal rendelkező csoport", "Gesamt und jede Gruppe mit Limit heute", "Total y cada grupo con límite hoy", "Total et chaque groupe limité aujourd'hui", "Total e cada grupo com limite hoje"],
        Choose => ["Choose", "Wybierz", "Kiválasztom", "Auswählen", "Elegir", "Choisir", "Escolher"],
        TotalItem => ["Screen time (total)", "Czas przed ekranem (suma)", "Képernyőidő (összesen)", "Bildschirmzeit (gesamt)", "Tiempo de pantalla (total)", "Temps d'écran (total)", "Tempo de ecrã (total)"],
        AppGroups => ["App groups", "Grupy aplikacji", "Alkalmazáscsoportok", "App-Gruppen", "Grupos de apps", "Groupes d'apps", "Grupos de apps"],
        AppsHint => ["Apps used today (this computer)", "Aplikacje użyte dziś (ten komputer)", "Ma használt alkalmazások (ez a gép)", "Heute genutzte Apps (dieser Computer)", "Apps usadas hoy (este ordenador)", "Apps utilisées aujourd'hui (cet ordinateur)", "Apps usadas hoje (este computador)"],
        NoAppsYet => ["No apps used yet today", "Dziś jeszcze bez aplikacji", "Ma még nem használtál alkalmazást", "Heute noch keine Apps genutzt", "Aún no se han usado apps hoy", "Aucune app utilisée aujourd'hui", "Ainda sem apps hoje"],
        PerDay => ["{l} today", "{l} dziś", "ma {l}", "heute {l}", "{l} hoy", "{l} aujourd'hui", "{l} hoje"],
        TrayAndWindow => ["Tray and window", "Zasobnik i okno", "Tálca és ablak", "Leiste und Fenster", "Bandeja y ventana", "Barre et fenêtre", "Bandeja e janela"],
        ShowLabel => ["Show the countdown next to the icon", "Pokazuj odliczanie obok ikony", "Visszaszámlálás az ikon mellett", "Countdown neben dem Symbol zeigen", "Mostrar la cuenta atrás junto al icono", "Afficher le compte à rebours près de l'icône", "Mostrar a contagem junto ao ícone"],
        OpenAtLogin => ["Open this window when I log in", "Otwieraj to okno po zalogowaniu", "Ablak megnyitása bejelentkezéskor", "Dieses Fenster beim Anmelden öffnen", "Abrir esta ventana al iniciar sesión", "Ouvrir cette fenêtre à la connexion", "Abrir esta janela ao iniciar sessão"],
        Theme => ["Appearance", "Wygląd", "Megjelenés", "Erscheinungsbild", "Apariencia", "Apparence", "Aparência"],
        ThemeSystem => ["System", "Systemowy", "Rendszer", "System", "Sistema", "Système", "Sistema"],
        ThemeLight => ["Light", "Jasny", "Világos", "Hell", "Claro", "Clair", "Claro"],
        ThemeDark => ["Dark", "Ciemny", "Sötét", "Dunkel", "Oscuro", "Sombre", "Escuro"],
        Nothing => ["Nothing chosen to show. Pick counters in Settings.", "Nic nie wybrano. Wybierz liczniki w ustawieniach.", "Nincs kiválasztva semmi. Válassz számlálókat a beállításokban.", "Nichts ausgewählt. Wähle Zähler in den Einstellungen.", "Nada elegido. Elige contadores en Ajustes.", "Rien de choisi. Choisis des compteurs dans Réglages.", "Nada escolhido. Escolhe contadores nas Definições."],
        WeekScreenTime => ["Screen time", "Czas przed ekranem", "Képernyőidő", "Bildschirmzeit", "Tiempo de pantalla", "Temps d'écran", "Tempo de ecrã"],
        Last7Days => ["Last 7 days", "Ostatnie 7 dni", "Az elmúlt 7 nap", "Letzte 7 Tage", "Últimos 7 días", "7 derniers jours", "Últimos 7 dias"],
        WeekTotal => ["Total", "Razem", "Összesen", "Gesamt", "Total", "Total", "Total"],
        DailyAverage => ["Daily average", "Średnio dziennie", "Napi átlag", "Tagesdurchschnitt", "Media diaria", "Moyenne par jour", "Média diária"],
        TodayShort => ["Today", "Dziś", "Ma", "Heute", "Hoy", "Auj.", "Hoje"],
        DailyLimitLine => ["Daily limit (as set now)", "Limit dzienny (obecne ustawienie)", "Napi korlát (jelenlegi beállítás)", "Tageslimit (aktuelle Einstellung)", "Límite diario (configuración actual)", "Limite quotidienne (réglage actuel)", "Limite diário (definição atual)"],
        GroupLimitLine => ["Group limit (as set now)", "Limit grupy (obecne ustawienie)", "Csoportkorlát (jelenlegi beállítás)", "Gruppenlimit (aktuelle Einstellung)", "Límite del grupo (configuración actual)", "Limite du groupe (réglage actuel)", "Limite do grupo (definição atual)"],
        MostUsed => ["Most used in this group", "Najczęściej używane w tej grupie", "Leggyakrabban használt ebben a csoportban", "Am meisten genutzt in dieser Gruppe", "Lo más usado en este grupo", "Les plus utilisées dans ce groupe", "Mais usadas neste grupo"],
        InGroup => ["In group: {g}", "W grupie: {g}", "Csoport: {g}", "In Gruppe: {g}", "En el grupo: {g}", "Dans le groupe : {g}", "No grupo: {g}"],
        OnlyHere => ["* Only time on this computer is counted.", "* Liczony jest tylko czas na tym komputerze.", "* Csak az ezen a gépen töltött idő számít.", "* Gezählt wird nur die Zeit auf diesem Computer.", "* Solo se cuenta el tiempo en este ordenador.", "* Seul le temps passé sur cet ordinateur est compté.", "* Só é contado o tempo neste computador."],
        AllToday => ["Today on all computers: {t}", "Dziś na wszystkich komputerach: {t}", "Ma az összes gépen: {t}", "Heute auf allen Computern: {t}", "Hoy en todos los ordenadores: {t}", "Aujourd'hui sur tous les ordinateurs : {t}", "Hoje em todos os computadores: {t}"],
        ShowWeek => ["Show the last 7 days", "Pokaż ostatnie 7 dni", "Az elmúlt 7 nap megjelenítése", "Letzte 7 Tage anzeigen", "Ver los últimos 7 días", "Voir les 7 derniers jours", "Ver os últimos 7 dias"],
    }
}

pub fn tr(lang: &str, k: K) -> &'static str {
    let i = LANGS.iter().position(|l| *l == lang).unwrap_or(0);
    row(k)[i]
}

/// `tr` with placeholders filled: `fill(lang, K::Left, &[("t", "1h")])`.
pub fn fill(lang: &str, k: K, args: &[(&str, &str)]) -> String {
    let mut s = tr(lang, k).to_string();
    for (name, value) in args {
        s = s.replace(&format!("{{{name}}}"), value);
    }
    s
}

/// chrono's locale for the date line.
pub fn chrono_locale(lang: &str) -> chrono::Locale {
    use chrono::Locale::*;
    match lang {
        "pl" => pl_PL,
        "hu" => hu_HU,
        "de" => de_DE,
        "es" => es_ES,
        "fr" => fr_FR,
        "pt" => pt_PT,
        _ => en_GB,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_language_falls_back_to_english_and_placeholders_fill() {
        assert_eq!(tr("xx", K::Settings), "Settings");
        assert_eq!(tr("pl", K::Settings), "Ustawienia");
        assert_eq!(fill("de", K::UsedOf, &[("u", "1h"), ("l", "3h")]), "1h von 3h genutzt");
    }

    #[test]
    fn translations_keep_the_english_placeholders() {
        use K::*;
        let keys = [Hello, Left, UsedOf, UsedToday, AllowedUntil, GroupUsedOf, AppToday, CountsTowards, UpdatedMin, PerDay, InGroup, AllToday];
        for k in keys {
            let en = row(k)[0];
            let wanted: Vec<&str> = ["{t}", "{u}", "{l}", "{g}", "{n}"].into_iter().filter(|p| en.contains(p)).collect();
            for (lang, text) in LANGS.iter().zip(row(k)) {
                for p in &wanted {
                    assert!(text.contains(p), "{k:?} in {lang} lacks {p}");
                }
            }
        }
    }
}

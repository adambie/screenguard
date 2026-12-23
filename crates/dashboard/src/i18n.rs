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
    AskMoreTime,
    AskSub,
    MoreTimeFor,
    HowMuch,
    Computer,
    Minutes,
    AskHint,
    AskSend,
    OneAtATime,
    NoConnection,
    WaitingTitle,
    AskedFor,
    AnswerHint,
    AddedTitle,
    PassTitle,
    PassBody,
    PassGiven,
    DeclinedTitle,
    DeclinedBody,
    RefTooSoon,
    RefFailed,
    RefAlready,
    RefNotClosed,
    AppSent,
    ClosedToday,
    ClosedSub,
    ClosedCount,
    NewClosedAt,
    BlockedByParents,
    GroupTimeUp,
    YouAsked,
    AskAllow,
    AskTime,
    WaitingShort,
    AskedShort,
    ClosedHint,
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
        AskMoreTime => ["Ask for more time", "Poproś o więcej czasu", "Több idő kérése", "Mehr Zeit erbitten", "Pedir más tiempo", "Demander plus de temps", "Pedir mais tempo"],
        AskSub => ["Your parents get the request", "Prośba trafi do rodziców", "A kérést a szüleid kapják meg", "Die Anfrage geht an deine Eltern", "La petición llega a tus padres", "La demande va à tes parents", "O pedido vai para os teus pais"],
        MoreTimeFor => ["More time for", "Więcej czasu na", "Mire kérsz időt", "Mehr Zeit für", "Más tiempo para", "Plus de temps pour", "Mais tempo para"],
        HowMuch => ["How much", "Ile", "Mennyit", "Wie viel", "Cuánto", "Combien", "Quanto"],
        Computer => ["The computer", "Komputer", "A számítógép", "Den Computer", "El ordenador", "L'ordinateur", "O computador"],
        Minutes => ["{n} min", "{n} min", "{n} perc", "{n} Min.", "{n} min", "{n} min", "{n} min"],
        AskHint => ["Your parents can add the time, give you a parent pass, or say no. One request can wait at a time.", "Rodzice mogą dodać czas, dać przepustkę albo odmówić. Naraz może czekać jedna prośba.", "A szüleid adhatnak időt, szülői engedélyt, vagy nemet mondhatnak. Egyszerre egy kérés várhat.", "Deine Eltern können Zeit dazugeben, eine Elternfreigabe geben oder Nein sagen. Es kann immer nur eine Anfrage warten.", "Tus padres pueden añadir el tiempo, darte un pase parental o decir que no. Solo puede esperar una petición a la vez.", "Tes parents peuvent ajouter le temps, te donner un laissez-passer ou dire non. Une seule demande peut attendre à la fois.", "Os teus pais podem adicionar o tempo, dar-te um passe dos pais ou dizer que não. Só pode esperar um pedido de cada vez."],
        AskSend => ["Ask for {t} more", "Poproś o {t} więcej", "Még {t} kérése", "{t} mehr erbitten", "Pedir {t} más", "Demander {t} de plus", "Pedir mais {t}"],
        OneAtATime => ["One request at a time", "Jedna prośba naraz", "Egyszerre egy kérés", "Nur eine Anfrage auf einmal", "Una petición cada vez", "Une demande à la fois", "Um pedido de cada vez"],
        NoConnection => ["No connection to your parents", "Brak połączenia z rodzicami", "Nincs kapcsolat a szüleiddel", "Keine Verbindung zu deinen Eltern", "Sin conexión con tus padres", "Pas de connexion avec tes parents", "Sem ligação aos teus pais"],
        WaitingTitle => ["Waiting for your parents", "Czekasz na odpowiedź rodziców", "Várakozás a szüleidre", "Warten auf deine Eltern", "Esperando a tus padres", "En attente de tes parents", "À espera dos teus pais"],
        AskedFor => ["You asked for {t} more", "Prośba o {t} więcej", "Kért idő: {t}", "Angefragt: {t} mehr", "Pediste {t} más", "Tu as demandé {t} de plus", "Pediste mais {t}"],
        AnswerHint => ["The answer shows here and as a notification.", "Odpowiedź pojawi się tutaj i jako powiadomienie.", "A válasz itt és értesítésként jelenik meg.", "Die Antwort erscheint hier und als Benachrichtigung.", "La respuesta aparece aquí y como notificación.", "La réponse s'affiche ici et en notification.", "A resposta aparece aqui e como notificação."],
        AddedTitle => ["Your parents added {t}", "Rodzice dodali {t}", "A szüleid hozzáadtak: {t}", "Deine Eltern haben {t} dazugegeben", "Tus padres añadieron {t}", "Tes parents ont ajouté {t}", "Os teus pais adicionaram {t}"],
        PassTitle => ["Parent pass: {t} left", "Przepustka: zostało {t}", "Szülői engedély: még {t}", "Elternfreigabe: noch {t}", "Pase parental: quedan {t}", "Laissez-passer : encore {t}", "Passe dos pais: restam {t}"],
        PassBody => ["No limits until it runs out, and nothing you use counts. Blocked apps and sites stay blocked.", "Bez limitów, dopóki trwa, i nic się nie liczy. Zablokowane aplikacje i strony zostają zablokowane.", "Amíg tart, nincs korlát, és semmi sem számít bele. A letiltott alkalmazások és oldalak letiltva maradnak.", "Keine Limits, solange sie läuft, und nichts wird gezählt. Gesperrte Apps und Seiten bleiben gesperrt.", "Sin límites mientras dure, y nada cuenta. Las apps y webs bloqueadas siguen bloqueadas.", "Pas de limites tant qu'il dure, et rien n'est compté. Les applis et sites bloqués le restent.", "Sem limites enquanto durar, e nada conta. Apps e sites bloqueados continuam bloqueados."],
        PassGiven => ["Your parents gave you a pass", "Rodzice dali ci przepustkę", "A szüleid szülői engedélyt adtak", "Deine Eltern haben dir eine Elternfreigabe gegeben", "Tus padres te dieron un pase parental", "Tes parents t'ont donné un laissez-passer", "Os teus pais deram-te um passe dos pais"],
        DeclinedTitle => ["Not this time", "Tym razem nie", "Most nem", "Diesmal nicht", "Esta vez no", "Pas cette fois", "Desta vez não"],
        DeclinedBody => ["Your parents said no.", "Rodzice odmówili.", "A szüleid nemet mondtak.", "Deine Eltern haben Nein gesagt.", "Tus padres dijeron que no.", "Tes parents ont dit non.", "Os teus pais disseram que não."],
        RefTooSoon => ["Wait a moment before asking again.", "Poczekaj chwilę, zanim poprosisz znowu.", "Várj egy kicsit, mielőtt újra kérsz.", "Warte kurz, bevor du wieder fragst.", "Espera un momento antes de volver a pedir.", "Attends un peu avant de redemander.", "Espera um pouco antes de pedir outra vez."],
        RefFailed => ["The request couldn't be sent. Try again later.", "Nie udało się wysłać prośby. Spróbuj później.", "A kérést nem sikerült elküldeni. Próbáld újra később.", "Die Anfrage konnte nicht gesendet werden. Versuch es später.", "No se pudo enviar la petición. Inténtalo más tarde.", "La demande n'a pas pu partir. Réessaie plus tard.", "Não foi possível enviar o pedido. Tenta mais tarde."],
        RefAlready => ["You already asked for this app today.", "Dziś już była prośba o tę aplikację.", "Ma már kérted ezt az alkalmazást.", "Du hast heute schon nach dieser App gefragt.", "Ya pediste esta app hoy.", "Tu as déjà demandé cette appli aujourd'hui.", "Já pediste esta app hoje."],
        RefNotClosed => ["This app can open now.", "Ta aplikacja może się już otworzyć.", "Ez az alkalmazás már megnyitható.", "Diese App kann jetzt öffnen.", "Esta app ya se puede abrir.", "Cette appli peut s'ouvrir maintenant.", "Esta app já pode abrir."],
        AppSent => ["Sent. Your parents will see it.", "Wysłano. Rodzice to zobaczą.", "Elküldve. A szüleid látni fogják.", "Gesendet. Deine Eltern sehen es.", "Enviado. Tus padres lo verán.", "Envoyé. Tes parents le verront.", "Enviado. Os teus pais vão ver."],
        ClosedToday => ["Closed today", "Zamknięte dziś", "Ma bezárva", "Heute geschlossen", "Cerradas hoy", "Fermées aujourd'hui", "Fechadas hoje"],
        ClosedSub => ["Apps that couldn't open", "Aplikacje, które nie mogły się otworzyć", "Alkalmazások, amelyek nem nyílhattak meg", "Apps, die nicht öffnen konnten", "Apps que no se pudieron abrir", "Applis qui n'ont pas pu s'ouvrir", "Apps que não puderam abrir"],
        ClosedCount => ["Apps closed today: {n}", "Zamknięte dziś aplikacje: {n}", "Ma bezárt alkalmazások: {n}", "Heute geschlossene Apps: {n}", "Apps cerradas hoy: {n}", "Applis fermées aujourd'hui : {n}", "Apps fechadas hoje: {n}"],
        NewClosedAt => ["New app · closed at {t}", "Nowa aplikacja · zamknięta o {t}", "Új alkalmazás · bezárva: {t}", "Neue App · geschlossen um {t}", "App nueva · cerrada a las {t}", "Nouvelle appli · fermée à {t}", "App nova · fechada às {t}"],
        BlockedByParents => ["Blocked by your parents", "Zablokowana przez rodziców", "A szüleid letiltották", "Von deinen Eltern gesperrt", "Bloqueada por tus padres", "Bloquée par tes parents", "Bloqueada pelos teus pais"],
        GroupTimeUp => ["{g}: time is up", "{g}: koniec czasu", "{g}: lejárt az idő", "{g}: Zeit ist um", "{g}: se acabó el tiempo", "{g} : plus de temps", "{g}: acabou o tempo"],
        YouAsked => ["You asked at {t}", "Prośba wysłana o {t}", "Kérés elküldve: {t}", "Gefragt um {t}", "Lo pediste a las {t}", "Demandé à {t}", "Pediste às {t}"],
        AskAllow => ["Ask to allow", "Poproś o zgodę", "Engedély kérése", "Um Erlaubnis bitten", "Pedir permiso", "Demander", "Pedir licença"],
        AskTime => ["Ask for time", "Poproś o czas", "Idő kérése", "Zeit erbitten", "Pedir tiempo", "Demander du temps", "Pedir tempo"],
        AskedShort => ["Asked", "Wysłano", "Elküldve", "Gefragt", "Pedido", "Demandé", "Pedido"],
        WaitingShort => ["Waiting", "Czeka", "Vár", "Wartet", "Esperando", "En attente", "À espera"],
        ClosedHint => ["Opening an app by mistake sends nothing. Your parents only hear about an app when you press Ask to allow.", "Otwarcie aplikacji przez przypadek niczego nie wysyła. Rodzice dowiedzą się o aplikacji dopiero, gdy naciśniesz Poproś o zgodę.", "Ha véletlenül nyitsz meg egy alkalmazást, semmi sem megy el. A szüleid csak akkor tudnak róla, ha megnyomod az Engedély kérése gombot.", "Eine App aus Versehen zu öffnen schickt nichts. Deine Eltern erfahren nur davon, wenn du auf Um Erlaubnis bitten drückst.", "Abrir una app sin querer no envía nada. Tus padres solo se enteran cuando pulsas Pedir permiso.", "Ouvrir une appli par erreur n'envoie rien. Tes parents ne le savent que si tu appuies sur Demander.", "Abrir uma app sem querer não envia nada. Os teus pais só sabem quando carregas em Pedir licença."],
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
        let keys = [Hello, Left, UsedOf, UsedToday, AllowedUntil, GroupUsedOf, AppToday, CountsTowards, UpdatedMin, PerDay, InGroup, AllToday, Minutes, AskSend, AskedFor, AddedTitle, PassTitle, ClosedCount, NewClosedAt, GroupTimeUp, YouAsked];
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

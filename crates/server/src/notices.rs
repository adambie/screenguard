//! Messages the server sends to a child's screen, in the profile's language.
//! They travel as `notify_user`, which every agent already shows. Extra time
//! needs none: the agent announces it when the new config arrives.

/// `(title, body)` for a parent pass of `minutes` that was given.
pub fn pass_given(lang: &str, minutes: u32) -> (String, String) {
    let (title, body) = match lang {
        "pl" => ("Przepustka od rodzica", "Przez {n} min nie obowiązują Cię limity."),
        "de" => ("Freigabe von den Eltern", "Für {n} Min. gelten keine Limits."),
        "es" => ("Pase de tus padres", "Durante {n} min no tienes límites."),
        "fr" => ("Laissez-passer des parents", "Aucune limite pendant {n} min."),
        "pt" => ("Passe dos pais", "Sem limites durante {n} min."),
        "hu" => ("Szülői engedély", "{n} percig nincs semmilyen korlát."),
        _ => ("Parent pass", "No limits for {n} min."),
    };
    (title.to_string(), body.replace("{n}", &minutes.to_string()))
}

/// The parent ended the pass early.
pub fn pass_ended(lang: &str) -> (String, String) {
    let (title, body) = match lang {
        "pl" => ("Przepustka od rodzica", "Przepustka się skończyła. Znów obowiązują zwykłe zasady."),
        "de" => ("Freigabe von den Eltern", "Die Freigabe ist beendet. Es gelten wieder die normalen Regeln."),
        "es" => ("Pase de tus padres", "El pase ha terminado. Vuelven las reglas habituales."),
        "fr" => ("Laissez-passer des parents", "Le laissez-passer est terminé. Les règles habituelles reviennent."),
        "pt" => ("Passe dos pais", "O passe terminou. Voltam as regras normais."),
        "hu" => ("Szülői engedély", "Az engedély véget ért. Újra a megszokott szabályok érvényesek."),
        _ => ("Parent pass", "The pass has ended. The usual rules apply again."),
    };
    (title.to_string(), body.to_string())
}

/// A request for more time was turned down.
pub fn request_declined(lang: &str) -> (String, String) {
    let (title, body) = match lang {
        "pl" => ("Prośba o czas", "Rodzic nie zgodził się na dodatkowy czas."),
        "de" => ("Zeitanfrage", "Deine Eltern haben die zusätzliche Zeit abgelehnt."),
        "es" => ("Petición de tiempo", "Tus padres no han aceptado darte más tiempo."),
        "fr" => ("Demande de temps", "Tes parents ont refusé le temps supplémentaire."),
        "pt" => ("Pedido de tempo", "Os teus pais não aceitaram dar mais tempo."),
        "hu" => ("Időkérés", "A szüleid nem adtak több időt."),
        _ => ("Time request", "Your parent said no to more time."),
    };
    (title.to_string(), body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_has_its_own_text() {
        let en = (pass_given("en", 15), pass_ended("en"), request_declined("en"));
        for lang in ["pl", "de", "es", "fr", "pt", "hu"] {
            assert_ne!(pass_given(lang, 15).1, en.0 .1, "{lang}");
            assert!(pass_given(lang, 15).1.contains("15"), "{lang}");
            assert_ne!(pass_ended(lang), en.1, "{lang}");
            assert_ne!(request_declined(lang), en.2, "{lang}");
        }
    }
}

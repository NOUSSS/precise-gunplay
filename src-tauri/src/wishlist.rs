// Liste de souhaits de PX-0 (bot Discord) : l'app la lit et la modifie, PX-0 envoie les alertes en message privé.
// PX-0 reconnaît le compte grâce au jeton d'accès du Riot Client, qu'il fait vérifier par Riot sans le garder.
use crate::app::Ctx;
use crate::util::*;
use serde_json::Value;
use std::rc::Rc;
use std::time::Duration;

const PX0_URL: &str = "https://px0.feitanx.com";

fn error_text(body: &Value) -> Option<String> {
    Some(match body.at("error").s() {
        "full" => format!("Votre liste est pleine ({} skins au maximum).", body.at("max").js_string()),
        "unknown_skin" => "PX-0 ne connaît pas encore ce skin. Réessayez après la prochaine mise à jour du jeu.".into(),
        "rate_limited" => "Trop de modifications d’un coup : patientez une minute.".into(),
        "riot_unavailable" => "Riot ne répond pas pour le moment : réessayez dans quelques minutes.".into(),
        "token" => "Riot a refusé la session : reconnectez-vous dans le Riot Client.".into(),
        "expired" => "Cette connexion a expiré : recommencez.".into(),
        _ => return None,
    })
}

fn is_link_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Ctx {
    async fn px0(self: &Rc<Self>, method: &str, path: &str) -> Res<Value> {
        let mut retry = true;
        loop {
            let token = self.client.tokens().map(|t| t.access).ok_or_else(|| Error::new("Compte non connecté. Lancez VALORANT et connectez-vous."))?;
            let req = self
                .http
                .request(method.parse().unwrap(), format!("{PX0_URL}/valorant/{path}"))
                .header("Authorization", format!("Bearer {token}"))
                .header("User-Agent", format!("PreciseGunplay/{}", self.up.version))
                .timeout(Duration::from_secs(15));
            let res = req.send().await.map_err(|_| Error::new("PX-0 ne répond pas. Vérifiez votre connexion puis réessayez."))?;
            let status = res.status();
            let body: Value = res.json().await.unwrap_or(Value::Null);
            // Jeton renouvelé par le Riot Client entre deux vérifications : on reprend le nouveau une fois.
            if status.as_u16() == 401 && retry {
                let _ = self.client.refresh_tokens().await;
                retry = false;
                continue;
            }
            if status.is_success() || body.at("linked") == &Value::Bool(false) {
                return Ok(body);
            }
            return Err(Error::new(error_text(&body).unwrap_or_else(|| format!("PX-0 a renvoyé une erreur ({}).", status.as_u16()))));
        }
    }

    pub async fn wishlist(self: &Rc<Self>, method: &str, skin_id: Option<&Value>) -> Res<Value> {
        match skin_id {
            None => self.px0("GET", "wishlist").await,
            Some(id) => {
                let id = id.js_string();
                if !is_uuid(&id) || id.bytes().any(|c| c.is_ascii_uppercase()) {
                    return err("Skin invalide.");
                }
                self.px0(method, &format!("wishlist/{id}")).await
            }
        }
    }

    // Connexion à PX-0 sans commande : Discord dans le navigateur (à qui écrire), puis QR code Riot Mobile (la session
    // Riot qui dure). PX-0 tient l'état de la liaison ; l'app le relit jusqu'à la fin.
    pub async fn px0_link_start(self: &Rc<Self>) -> Res<Value> {
        self.px0("POST", "link").await
    }

    pub async fn px0_link(self: &Rc<Self>, id: &Value, qr: bool) -> Res<Value> {
        let id = id.js_string();
        if !is_link_id(&id) {
            return err("Connexion invalide.");
        }
        if qr {
            self.px0("POST", &format!("link/{id}/qr")).await
        } else {
            self.px0("GET", &format!("link/{id}")).await
        }
    }
}

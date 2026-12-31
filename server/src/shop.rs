//! Buying one episode. TACHYON creates the payment and answers for its result;
//! this server holds no Stripe key and the browser never chooses the amount.
use crate::{access::PRICE_YEN, http::*};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use worker::*;

const SIGNATURE_AGE_SECONDS: i64 = 300;

pub struct Shop {
    api_url: String,
    tenant_id: String,
    api_key: String,
    webhook_secret: String,
}
#[derive(Deserialize)]
pub struct Order {
    id: String,
    amount_yen: i64,
    status: String,
    payment_intent_id: Option<String>,
    payment_form: Option<String>,
}
#[derive(Deserialize, Serialize)]
pub struct Purchase {
    series_id: String,
    number: u32,
    amount_yen: i64,
    status: String,
    paid_at: i64,
}
/// A payment as TACHYON or a Stripe event describes it.
struct Payment<'a> {
    id: &'a str,
    status: &'a str,
    amount: Option<i64>,
    currency: Option<&'a str>,
    order_id: Option<&'a str>,
}
#[derive(Debug, PartialEq)]
enum Verdict {
    Paid,
    Open,
    Canceled,
    /// Not the payment of this order. Never unlocks anything.
    Foreign,
}

fn judge(order: &Order, payment: &Payment) -> Verdict {
    if order.payment_intent_id.as_deref() != Some(payment.id)
        || payment.order_id != Some(&order.id)
        || payment.amount != Some(order.amount_yen)
        || !payment
            .currency
            .is_some_and(|c| c.eq_ignore_ascii_case("jpy"))
    {
        return Verdict::Foreign;
    }
    match payment.status {
        "succeeded" => Verdict::Paid,
        "canceled" => Verdict::Canceled,
        _ => Verdict::Open,
    }
}

/// Stripe's scheme, which TACHYON re-signs with this tenant's secret:
/// `t={seconds},v1={hex HMAC-SHA256 of "{t}.{body}"}`.
fn signed(secret: &str, header: &str, body: &str, now_seconds: i64) -> bool {
    let fields = || header.split(',').filter_map(|p| p.trim().split_once('='));
    let Some(time) = fields().find(|(k, _)| *k == "t").map(|(_, v)| v) else {
        return false;
    };
    let fresh = time
        .parse::<i64>()
        .is_ok_and(|t| (now_seconds - t).abs() <= SIGNATURE_AGE_SECONDS);
    fresh
        && fields().filter(|(k, _)| *k == "v1").any(|(_, hex)| {
            let bytes: Option<Vec<u8>> = (hex.len() % 2 == 0 && hex.is_ascii())
                .then(|| {
                    (0..hex.len())
                        .step_by(2)
                        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
                        .collect()
                })
                .flatten();
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any length");
            mac.update(format!("{time}.{body}").as_bytes());
            bytes.is_some_and(|bytes| mac.verify_slice(&bytes).is_ok())
        })
}

impl Shop {
    /// None until every setting is present: paid episodes then stay locked.
    pub fn from_env(env: &Env) -> Option<Self> {
        Some(Self {
            api_url: setting(env, "TACHYON_API_URL")?,
            tenant_id: setting(env, "TACHYON_TENANT_ID")?,
            api_key: setting(env, "TACHYON_PAYMENT_API_KEY")?,
            webhook_secret: setting(env, "PAYMENT_WEBHOOK_SECRET")?,
        })
    }

    async fn ask(&self, path: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        let mut response = call(
            Method::Post,
            &format!("{}{path}", self.api_url),
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {}", self.api_key)),
                ("x-operator-id", &self.tenant_id),
            ],
            Some(body.to_string()),
        )
        .await?;
        if response.status_code() != 200 {
            return Err(format!("TACHYON payment answered {}", response.status_code()).into());
        }
        response.json().await
    }

    /// The payment form's settings: a new payment, or the order's unfinished one.
    async fn payment_form(&self, db: &D1Database, order: &Order) -> Result<serde_json::Value> {
        if let Some(form) = &order.payment_form {
            return Ok(serde_json::from_str(form)?);
        }
        let answer = self
            .ask(
                "/v1/graphql",
                serde_json::json!({
                    "query": "mutation($input: CreatePublicPaymentIntentInput!) { createPublicPaymentIntent(input: $input) { clientSecret publishableKey paymentIntentId stripeAccount } }",
                    "variables": {"input": {
                        "tenantId": self.tenant_id, "amountMinorUnits": order.amount_yen, "currency": "JPY",
                        "metadata": [{"key": "order_id", "value": order.id}],
                        // The same order always gets the same payment.
                        "idempotencyKey": format!("manga-order:{}", order.id)
                    }}
                }),
            )
            .await?;
        let payment = &answer["data"]["createPublicPaymentIntent"];
        let Some(id) = payment["paymentIntentId"].as_str() else {
            console_error!("payment was not created: {}", answer["errors"]);
            return Err("TACHYON did not create the payment".into());
        };
        let form = serde_json::json!({
            "clientSecret": payment["clientSecret"], "publishableKey": payment["publishableKey"],
            "stripeAccount": payment["stripeAccount"]
        });
        db.prepare("UPDATE orders SET payment_intent_id = ?, payment_form = ? WHERE id = ? AND status = 'pending'")
            .bind(&[id.into(), form.to_string().into(), order.id.as_str().into()])?
            .run()
            .await?;
        Ok(form)
    }

    async fn live(
        &self,
        db: &D1Database,
        member: &str,
        series: &str,
        number: u32,
    ) -> Result<Option<Order>> {
        db.prepare("SELECT id, amount_yen, status, payment_intent_id, payment_form FROM orders WHERE member_id = ? AND series_id = ? AND number = ? AND status IN ('pending', 'paid')")
            .bind(&[member.into(), series.into(), number.into()])?
            .first(None)
            .await
    }

    async fn apply(&self, db: &D1Database, order: &Order, payment: &Payment<'_>) -> Result<bool> {
        let verdict = judge(order, payment);
        let sql = match verdict {
            Verdict::Paid => {
                "UPDATE orders SET status = 'paid', paid_at = ?, payment_form = NULL WHERE id = ? AND status = 'pending'"
            }
            Verdict::Canceled => {
                "UPDATE orders SET status = 'canceled', canceled_at = ?, payment_form = NULL WHERE id = ? AND status = 'pending'"
            }
            Verdict::Open => return Ok(false),
            Verdict::Foreign => {
                console_error!("a payment does not match order {}", order.id);
                return Ok(false);
            }
        };
        db.prepare(sql)
            .bind(&[num(now()), order.id.as_str().into()])?
            .run()
            .await?;
        Ok(verdict == Verdict::Paid)
    }

    /// Asks TACHYON about an unfinished order. Whether it is paid now.
    async fn settle(&self, db: &D1Database, order: &Order) -> Result<bool> {
        if order.status == "paid" {
            return Ok(true);
        }
        let Some(id) = &order.payment_intent_id else {
            return Ok(false);
        };
        let answer = self
            .ask(
                "/v1/payment/stripe/payment-intents/confirm",
                serde_json::json!({"tenantId": self.tenant_id, "paymentIntentId": id}),
            )
            .await?;
        let payment = Payment {
            id: answer["paymentIntentId"].as_str().unwrap_or_default(),
            status: answer["status"].as_str().unwrap_or_default(),
            amount: answer["amountMinorUnits"].as_i64(),
            currency: answer["currency"].as_str(),
            order_id: answer["metadata"]["order_id"].as_str(),
        };
        self.apply(db, order, &payment).await
    }

    /// Whether the member may read the episode. An order left unfinished, such
    /// as by a closed tab, is asked about first.
    pub async fn owns(
        &self,
        db: &D1Database,
        member: &str,
        series: &str,
        number: u32,
        ask: bool,
    ) -> Result<bool> {
        let Some(order) = self.live(db, member, series, number).await? else {
            return Ok(false);
        };
        if order.status == "paid" || !ask {
            return Ok(order.status == "paid");
        }
        // An outage must not hide the preview.
        Ok(self.settle(db, &order).await.unwrap_or_else(|error| {
            console_error!("{error}");
            false
        }))
    }

    /// Starts or continues a purchase. None when the episode is already bought.
    pub async fn buy(
        &self,
        db: &D1Database,
        member: &str,
        series: &str,
        number: u32,
    ) -> Result<Option<serde_json::Value>> {
        for _ in 0..2 {
            db.prepare("INSERT INTO orders (id, member_id, series_id, number, amount_yen, created_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING")
                .bind(&[
                    format!("ord_{}", random_token()?).into(),
                    member.into(),
                    series.into(),
                    number.into(),
                    PRICE_YEN.into(),
                    num(now()),
                ])?
                .run()
                .await?;
            let Some(order) = self.live(db, member, series, number).await? else {
                continue;
            };
            if self.settle(db, &order).await? {
                return Ok(None);
            }
            // A canceled payment closes its order, and the next turn opens one.
            if let Some(order) = self.live(db, member, series, number).await? {
                return self.payment_form(db, &order).await.map(Some);
            }
        }
        Err("No order could be opened".into())
    }

    pub async fn purchases(&self, db: &D1Database, member: &str) -> Result<Vec<Purchase>> {
        db.prepare("SELECT series_id, number, amount_yen, status, paid_at FROM orders WHERE member_id = ? AND status IN ('paid', 'refunded') AND paid_at IS NOT NULL ORDER BY paid_at DESC LIMIT 500")
            .bind(&[member.into()])?
            .all()
            .await?
            .results()
    }

    /// Events TACHYON forwards. They cover a closed tab and refunds.
    pub async fn webhook(&self, req: &mut Request, db: &D1Database, tenant: &str) -> Result<u16> {
        let signature = req.headers().get("stripe-signature")?.unwrap_or_default();
        let body = req.text().await?;
        if tenant != self.tenant_id
            || !signed(&self.webhook_secret, &signature, &body, now() / 1000)
        {
            return Ok(400);
        }
        #[derive(Deserialize)]
        struct Event {
            #[serde(rename = "type")]
            kind: String,
            data: Data,
        }
        #[derive(Deserialize)]
        struct Data {
            object: Object,
        }
        #[derive(Deserialize)]
        struct Object {
            #[serde(default)]
            id: String,
            #[serde(default)]
            status: String,
            amount: Option<i64>,
            currency: Option<String>,
            payment_intent: Option<String>,
            refunded: Option<bool>,
            #[serde(default)]
            metadata: HashMap<String, String>,
        }
        let Ok(event) = serde_json::from_str::<Event>(&body) else {
            return Ok(400);
        };
        let object = event.data.object;
        match event.kind.as_str() {
            "payment_intent.succeeded" => {
                let order = db
                    .prepare("SELECT id, amount_yen, status, payment_intent_id, payment_form FROM orders WHERE payment_intent_id = ?")
                    .bind(&[object.id.as_str().into()])?
                    .first::<Order>(None)
                    .await?;
                if let Some(order) = order {
                    let payment = Payment {
                        id: &object.id,
                        status: &object.status,
                        amount: object.amount,
                        currency: object.currency.as_deref(),
                        order_id: object.metadata.get("order_id").map(String::as_str),
                    };
                    self.apply(db, &order, &payment).await?;
                }
            }
            // `refunded` is true only once the whole amount went back.
            "charge.refunded" if object.refunded == Some(true) => {
                let id = object.payment_intent.unwrap_or_default();
                // Events may arrive in any order, so a pending order closes too.
                db.prepare("UPDATE orders SET status = 'refunded', refunded_at = ?, paid_at = COALESCE(paid_at, created_at), payment_form = NULL WHERE payment_intent_id = ? AND status IN ('pending', 'paid')")
                    .bind(&[num(now()), id.into()])?
                    .run()
                    .await?;
            }
            _ => {}
        }
        Ok(200)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_orders_own_full_payment_unlocks() {
        let order = Order {
            id: "ord_1".into(),
            amount_yen: 60,
            status: "pending".into(),
            payment_intent_id: Some("pi_1".into()),
            payment_form: None,
        };
        let pay = |id, status, amount, currency, order_id| {
            judge(
                &order,
                &Payment {
                    id,
                    status,
                    amount: Some(amount),
                    currency: Some(currency),
                    order_id: Some(order_id),
                },
            )
        };
        assert_eq!(pay("pi_1", "succeeded", 60, "jpy", "ord_1"), Verdict::Paid);
        assert_eq!(pay("pi_1", "processing", 60, "jpy", "ord_1"), Verdict::Open);
        assert_eq!(pay("pi_1", "", 60, "jpy", "ord_1"), Verdict::Open);
        assert_eq!(
            pay("pi_1", "canceled", 60, "jpy", "ord_1"),
            Verdict::Canceled
        );
        for wrong in [
            pay("pi_2", "succeeded", 60, "jpy", "ord_1"),
            pay("pi_1", "succeeded", 50, "jpy", "ord_1"),
            pay("pi_1", "succeeded", 60, "usd", "ord_1"),
            pay("pi_1", "succeeded", 60, "jpy", "ord_2"),
        ] {
            assert_eq!(wrong, Verdict::Foreign);
        }
    }

    #[test]
    fn accepts_only_fresh_signatures_of_the_exact_body() {
        // echo -n '100.{"a":1}' | openssl dgst -sha256 -hmac whsec_test
        let hex = "7858c93206e692dc5ced98253044166c5281f5ade1564f9c452736a3a8ee8d56";
        let header = format!("t=100,v1=00,v1={hex}");
        assert!(signed("whsec_test", &header, r#"{"a":1}"#, 200));
        assert!(!signed("whsec_test", &header, r#"{"a":2}"#, 200));
        assert!(!signed("whsec_other", &header, r#"{"a":1}"#, 200));
        assert!(!signed("whsec_test", &header, r#"{"a":1}"#, 401));
        for bad in [
            "",
            "t=100",
            "t=100,v1=",
            "t=100,v1=zz",
            "v1=00",
            "t=100,v1=あ",
        ] {
            assert!(!signed("whsec_test", bad, r#"{"a":1}"#, 100));
        }
    }
}

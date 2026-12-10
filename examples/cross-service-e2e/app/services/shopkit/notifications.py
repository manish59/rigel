"""Notifications service: Kafka events in, SMTP email out."""

import asyncio
import html
from email.message import EmailMessage
from urllib.parse import quote

import aiosmtplib

from shopkit import common as c

FROM = c.env("SMTP_FROM", "ShopKit <no-reply@shopkit.test>")


async def on_start(app):
    """Consume user and order events."""
    return [c.spawn_consumer([c.TOPIC_USER, c.TOPIC_ORDER], "notifications", handle)]


app = c.create_app("notifications", "notifications", kafka=False, on_start=on_start)


def dollars(cents: int) -> str:
    """Format cents as 12.34."""
    return f"{cents // 100}.{cents % 100:02d}"


async def send(to: str, subject: str, text: str) -> None:
    """Send a plain + HTML mail; a failure is logged and skipped."""
    msg = EmailMessage()
    msg["From"] = FROM
    msg["To"] = to
    msg["Subject"] = subject
    msg.set_content(text, cte="7bit")
    body = "<br>\n".join(html.escape(line) for line in text.splitlines())
    msg.add_alternative(f"<html><body><p>{body}</p></body></html>", subtype="html", cte="7bit")
    errors = []
    for target in c.env("SMTP_HOSTS", "rigel-runner:2525,host.docker.internal:2525").split(","):
        host, _, port = target.strip().rpartition(":")
        if not host:
            continue
        try:
            await asyncio.wait_for(
                aiosmtplib.send(
                    msg,
                    sender="no-reply@shopkit.test",
                    recipients=[to],
                    hostname=host,
                    port=int(port),
                    start_tls=False,
                    use_tls=False,
                    timeout=3,
                ),
                timeout=5,
            )
            c.log("mail_sent", to=to, subject=subject, via=target.strip())
            return
        except Exception as exc:
            errors.append(f"{target.strip()}: {exc.__class__.__name__}")
    c.log("mail_failed", to=to, subject=subject, errors=errors)


async def handle(event: dict) -> None:
    """Turn one event into at most one mail."""
    kind = event.get("type")
    if kind not in ("user.registered", "order.confirmed", "order.payment_failed", "order.shipped"):
        return
    # Idempotent per event: a replayed event sends nothing.
    if not await c.redis.set(f"notified:{event['event_id']}", "1", nx=True, ex=86400):
        c.log("event_duplicate", type=kind)
        return
    to = event["email"]
    if kind == "user.registered":
        code = await c.redis.get(f"verify:{to}")
        if not code:
            c.log("mail_skipped", reason="no pending code", to=to)
            return
        link = f"{c.env('PUBLIC_BASE_URL', 'http://localhost:18080')}/auth/verify-link?email={quote(to, safe='')}&code={code}"
        await send(
            to,
            "Verify your ShopKit account",
            f"Hi {event.get('name', '')},\n\nYour verification code is {code}\n\nOr open this link: {link}\n",
        )
    elif kind == "order.confirmed":
        oid = event["order_id"]
        await send(to, f"Order confirmed: {oid}", f"Thanks for your order {oid}.\n\nTotal: ${dollars(event['total_cents'])}\n")
    elif kind == "order.payment_failed":
        oid = event["order_id"]
        await send(to, f"Payment failed for order {oid}", f"We could not charge your card for order {oid}.\n")
    elif kind == "order.shipped":
        oid = event["order_id"]
        await send(
            to,
            f"Your order has shipped: {oid}",
            f"Order {oid} is on its way.\n\nCarrier: {event['carrier']}\nTracking number: {event['tracking_number']}\n",
        )

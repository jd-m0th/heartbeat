#!/usr/bin/env python3
"""hb_mail — envía correos usando las credenciales SMTP YA guardadas en
heartbeat (pestaña Email), sin que el script vea nunca la contraseña.

Cómo funciona: el script NO habla SMTP; hace POST al API local del servidor
(http://127.0.0.1:9876/api/smtp/send) con el id de la credencial guardada.
El servidor descifra el password desde config/smtp_secrets.enc y él mismo
envía el mensaje. El único secreto que necesita este helper es el token de
API (config/api_token), que ya tienen los scripts programados por diseño.

Uso como biblioteca (desde cualquier script .py):

    import sys; sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'scripts'))
    from hb_mail import send_mail
    ok, msg = send_mail(to="a@x.com, b@y.com", subject="hola", body="...")
    # config_id opcional: si se omite se usa la PRIMERA credencial guardada
    # con contraseña (o la única si solo hay una).

Uso como CLI (también sirve como tarea programada "enviar correo"):

    python3 scripts/hb_mail.py --to "a@x.com,b@y.com" --subject "hola" --body "..."
    python3 scripts/hb_mail.py --config smtp_xxx --to yo@ejemplo.com --subject test

Admite varios destinatarios separados por coma o punto y coma (máx 20).
Códigos de salida: 0 = enviado, 1 = error (mensaje en stderr/stdout).
"""
import argparse
import base64
import json
import os
import sys
import urllib.request
import urllib.error

BASE = "http://127.0.0.1:9876"
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def _api_token():
    path = os.path.join(ROOT, "config", "api_token")
    try:
        with open(path) as f:
            return f.read().strip()
    except OSError:
        raise RuntimeError("no se puede leer config/api_token (¿servidor heartbeat existente?)")


def _request(method, path, payload=None, timeout=30):
    req = urllib.request.Request(
        BASE + path,
        method=method,
        data=json.dumps(payload).encode() if payload is not None else None,
        headers={"Content-Type": "application/json", "X-API-Token": _api_token()},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        try:
            return json.load(e)
        except Exception:
            return {"success": False, "message": "HTTP %s" % e.code}
    except urllib.error.URLError as e:
        return {"success": False, "message": "servidor heartbeat inalcanzable: %s" % e.reason}


def default_config_id():
    """Devuelve el id de una credencial guardada con contraseña (la única, o la primera)."""
    d = _request("GET", "/api/smtp/configs")
    configs = [c for c in (d.get("configs") or []) if c.get("has_password")]
    if not configs:
        raise RuntimeError("no hay credenciales SMTP guardadas con contraseña (pestaña Email)")
    return configs[0]["id"]


def send_mail(to, subject="", body="", config_id=None, html=None, attachments=None):
    """Envía UN correo (to puede ser una lista separada por ',' o ';').
    `html` (opcional): versión HTML del mensaje — el servidor la envía como
    multipart/alternative con `body` como fallback de texto plano.
    `attachments` (opcional): lista de rutas de archivos locales; se envían
    como adjuntos (multipart/mixed, máx 10 archivos, 8 MB c/u, 20 MB total).
    Devuelve (ok: bool, message: str)."""
    try:
        if config_id is None:
            config_id = default_config_id()
        payload = {"config_id": config_id, "to": to, "subject": subject, "body": body}
        if html:
            payload["html"] = html
        if attachments:
            atts = []
            for path in attachments:
                with open(path, "rb") as f:
                    data = f.read()
                atts.append({"filename": os.path.basename(path),
                             "data_base64": base64.b64encode(data).decode("ascii")})
            payload["attachments"] = atts
        d = _request("POST", "/api/smtp/send", payload)
        ok = bool(d.get("success"))
        msg = d.get("message") or ("ok" if ok else "respuesta vacía")
        if ok and attachments:
            # Salvaguarda: un servidor viejo ignora `attachments` en silencio y
            # responde success sin adjuntar nada. Exigimos confirmación.
            n = d.get("attachments_sent")
            if n != len(attachments):
                return False, ("el servidor NO confirmó los adjuntos "
                               "(attachments_sent=%s, esperados=%d) — ¿servidor "
                               "con un binario sin soporte de adjuntos? NO se "
                               "borrará nada local." % (n, len(attachments)))
        return ok, msg
    except RuntimeError as e:
        return False, str(e)


def main():
    p = argparse.ArgumentParser(description="Enviar correo con credenciales SMTP guardadas en heartbeat")
    p.add_argument("--to", required=True, help="destinatarios separados por ',' o ';'")
    p.add_argument("--subject", default="", help="asunto")
    p.add_argument("--body", default="", help="cuerpo del mensaje")
    p.add_argument("--config", default=None, help="id de credencial guardada (por defecto, la primera con contraseña)")
    p.add_argument("--html-file", default=None, help="archivo con la versión HTML (multipart/alternative)")
    p.add_argument("--attach", action="append", default=[], help="archivo adjunto (repetible)")
    a = p.parse_args()
    html_body = None
    if a.html_file:
        with open(a.html_file, encoding="utf-8") as f:
            html_body = f.read()
    ok, msg = send_mail(a.to, a.subject, a.body, a.config, html=html_body, attachments=a.attach or None)
    print(("✓ " if ok else "✗ ") + msg)
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()

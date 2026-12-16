#!/usr/bin/env python3
"""
rss_watch.py — Vigila fuentes RSS/Atom y avisa por correo SOLO si hay novedades.

  · Lee la lista de fuentes de config/rss_watch.json (se crea con ejemplos la
    primera vez; edítala a mano o usa --add-feed / --remove-feed).
  · Soporta RSS 2.0 y Atom indistintamente: el formato se detecta solo.
  · Guarda lo ya visto en config/rss_watch_state.json. La primera vez que
    consulta una fuente la «siembra» sin enviar correo; después sólo avisa de
    las entradas nuevas (dedupe por guid/id/enlace).
  · El aviso se envía con hb_mail (credencial SMTP guardada; HTML con
    fallback de texto plano). --to admite nombres de la libreta de contactos
    o correos, separados por ',' o ';' (máx. 20, sin duplicados).

Uso:
  python3 scripts/rss_watch.py --to "Maira"          vigilar y avisar
  python3 scripts/rss_watch.py --to m0th --dry-run   vista previa sin enviar
  python3 scripts/rss_watch.py --list                fuentes actuales
  python3 scripts/rss_watch.py --add-feed URL [--name X]
  python3 scripts/rss_watch.py --remove-feed URL
  python3 scripts/rss_watch.py --init                (re)sembrar sin avisar

Opciones: --n N (novedades máx. por fuente, defecto 3) · --config ID_SMTP
Códigos de salida: 0 normal · 1 error (p. ej. todas las fuentes fallan).
"""

import argparse
import concurrent.futures
import hashlib
import html as html_mod
import json
import os
import re
import sys
import time
import urllib.request
import xml.etree.ElementTree as ET
from datetime import datetime, timezone

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from hb_mail import send_mail  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UA = {"User-Agent": "Mozilla/5.0 (compatible; HeartbeatRSSWatch/1.0)"}
CFG_PATH = os.path.join(ROOT, "config", "rss_watch.json")
STATE_PATH = os.path.join(ROOT, "config", "rss_watch_state.json")
MAX_SEEN = 400          # ids guardados por fuente (se descartan los más viejos)

# Fuentes por defecto la primera vez (edítalas luego en config/rss_watch.json).
DEFAULT_FEEDS = [
    {"name": "Hackaday", "url": "https://hackaday.com/blog/feed/"},
    {"name": "Ars Technica", "url": "https://feeds.arstechnica.com/arstechnica/index"},
    {"name": "HN frontpage", "url": "https://hnrss.org/frontpage"},
]


# ── infraestructura ───────────────────────────────────────────────────────────

def _get_text(url, timeout=12, intentos=2):
    req = urllib.request.Request(url, headers=UA)
    last = None
    for i in range(max(1, intentos)):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.read().decode("utf-8", "replace")
        except Exception as e:
            last = e
            if i + 1 < intentos:
                time.sleep(1.0)
    raise last


def _clean(s):
    s = re.sub(r"<[^>]+>", "", s or "")
    return re.sub(r"\s+", " ", s).strip()


def _save_json_atomic(path, data):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)
    os.replace(tmp, path)


def _local(tag):
    return tag.split("}")[-1]


# ── configuración de fuentes ──────────────────────────────────────────────────

def load_config():
    if not os.path.exists(CFG_PATH):
        _save_json_atomic(CFG_PATH, {"feeds": DEFAULT_FEEDS})
        print(f"ℹ Creada config de ejemplo en {CFG_PATH} — edítala con tus fuentes.")
    try:
        with open(CFG_PATH, encoding="utf-8") as f:
            data = json.load(f)
        feeds = data.get("feeds") if isinstance(data, dict) else None
        return data if isinstance(feeds, list) else {"feeds": []}
    except (OSError, ValueError):
        return {"feeds": []}


def save_config(cfg):
    _save_json_atomic(CFG_PATH, cfg)


# ── estado (ids ya vistos) ────────────────────────────────────────────────────

def load_state():
    try:
        with open(STATE_PATH, encoding="utf-8") as f:
            data = json.load(f)
        if isinstance(data, dict) and isinstance(data.get("feeds"), dict):
            return data
    except (OSError, ValueError):
        pass
    return {"version": 1, "feeds": {}}


def save_state(state):
    state["version"] = 1
    for url, st in state["feeds"].items():
        seen = st.get("seen") or []
        if len(seen) > MAX_SEEN:
            st["seen"] = seen[-MAX_SEEN:]
        st["updated"] = datetime.now(timezone.utc).isoformat(timespec="seconds")
    _save_json_atomic(STATE_PATH, state)


# ── lectura de fuentes (RSS 2.0 y Atom) ──────────────────────────────────────

def parse_feed(xml_txt):
    """Devuelve (titulo_feed, [ {id,title,link,pub}, … ]) o lanza excepción."""
    root = ET.fromstring(xml_txt)
    title = ""
    title_fallback = ""
    items = []
    for el in root.iter():
        if _local(el.tag) == "item" or _local(el.tag) == "entry":
            raw_id, raw_title, raw_link, raw_pub = "", "", "", ""
            for ch in el:
                tag = _local(ch.tag)
                txt = (ch.text or "").strip()
                if tag in ("guid", "id") and txt and not raw_id:
                    raw_id = txt
                elif tag == "title" and txt and not raw_title:
                    raw_title = txt
                elif tag == "link":
                    href = (ch.get("href") or "").strip()
                    if href and (ch.get("rel") or "alternate") == "alternate" and not raw_link:
                        raw_link = href
                    elif txt and txt.startswith("http") and not raw_link:
                        raw_link = txt
                elif tag in ("pubDate", "published", "updated", "date") and txt and not raw_pub:
                    raw_pub = txt
            if raw_title:
                ident = raw_id or raw_link or hashlib.sha1(
                    (raw_title + raw_pub).encode("utf-8", "replace")).hexdigest()[:20]
                items.append({"id": ident, "title": _clean(raw_title),
                              "link": raw_link if raw_link.startswith("http") else "",
                              "pub": raw_pub})
    # título del canal/feed (channel/title o feed/title)
    for el in root.iter():
        if _local(el.tag) in ("channel", "feed"):
            for ch in el:
                if _local(ch.tag) == "title" and (ch.text or "").strip():
                    title = _clean(ch.text)
                    break
        if title:
            break
    return title or title_fallback, items


def check_feed(feed):
    """(feed, titulo, items, error) — nunca lanza."""
    url = feed["url"]
    try:
        titulo, items = parse_feed(_get_text(url))
        return feed, titulo or feed.get("name", url), items, None
    except Exception as e:
        return feed, feed.get("name", url), [], str(e)


# ── destinatarios (libreta de contactos) ─────────────────────────────────────

def load_contacts():
    try:
        with open(os.path.join(ROOT, "config", "contacts.json"), encoding="utf-8") as f:
            data = json.load(f)
        return data if isinstance(data, list) else []
    except (OSError, ValueError):
        return []


def resolve_recipients(raw):
    """Cada token de --to puede ser un correo exacto o un nombre de la libreta."""
    contacts = load_contacts()
    by_email = {c.get("email", "").lower(): c for c in contacts if c.get("email")}
    by_name = {}
    for c in contacts:
        n = (c.get("name") or "").strip().lower()
        if n:
            by_name.setdefault(n, c)
    emails, names = [], {}
    for tok in re.split(r"[;,]", raw or ""):
        tok = tok.strip().lower()
        if not tok:
            continue
        if tok in by_email:
            c = by_email[tok]
            emails.append(c["email"])
            names[c["email"]] = c.get("name", "") or tok
        elif tok in by_name:
            c = by_name[tok]
            emails.append(c["email"])
            names[c["email"]] = c.get("name", "")
        else:
            emails.append(tok)
            names[tok] = ""
    out, seen = [], set()
    for e in emails:
        k = e.lower()
        if k not in seen:
            seen.add(k)
            out.append(e)
    return out[:20], names


# ── correo ────────────────────────────────────────────────────────────────────

def build_email(novedades, avisos, nombre):
    """Devuelve (subject, plain, html). novedades=[(fuente, [item,…]), …]"""
    total = sum(len(it) for _, it in novedades)
    saludo = f"Hola, {nombre}!" if nombre else "¡Hola!"
    subject = f"📡 rss_watch: {total} novedad{'es' if total != 1 else ''} nueva{'s' if total != 1 else ''}"

    plain, html_parts = [], []
    html_parts.append(
        '<div style="font-family:Segoe UI,Arial,sans-serif;max-width:640px">'
        f'<p>{html_mod.escape(saludo)}</p>'
        f"<p>rss_watch ha encontrado <b>{total}</b> novedad"
        f"{'es' if total != 1 else ''}:</p>")
    for fuente, items in novedades:
        plain.append(f"\n▸ {fuente} ({len(items)})")
        html_parts.append(
            f'<h3 style="margin:14px 0 6px;color:#0a6e4a;border-bottom:1px solid #ddd">'
            f'{html_mod.escape(fuente)} ({len(items)})</h3>')
        for it in items:
            fecha = f" — {it['pub'][:25]}" if it["pub"] else ""
            plain.append(f"  · {it['title']}{fecha}")
            if it["link"]:
                plain.append(f"    {it['link']}")
            if it["link"]:
                html_parts.append(
                    f'<p style="margin:4px 0">• <a href="{html_mod.escape(it["link"])}" '
                    f'style="color:#0a6e4a">{html_mod.escape(it["title"])}</a>'
                    f'<span style="color:#888;font-size:0.85em">{html_mod.escape(fecha)}</span></p>')
            else:
                html_parts.append(
                    f'<p style="margin:4px 0">• {html_mod.escape(it["title"])}'
                    f'<span style="color:#888;font-size:0.85em">{html_mod.escape(fecha)}</span></p>')
    for a in avisos:
        plain.append(f"\n⚠ {a}")
        html_parts.append(f'<p style="color:#b00">⚠ {html_mod.escape(a)}</p>')
    plain.append("\n—\nEnviado por rss_watch (Heartbeat).")
    html_parts.append('<p style="color:#888;font-size:0.8em;margin-top:14px">'
                      "—\nEnviado por rss_watch (Heartbeat).</p></div>")
    return subject, "\n".join(plain), "".join(html_parts)


# ── núcleo ────────────────────────────────────────────────────────────────────

def main():
    ap = argparse.ArgumentParser(description="Vigila fuentes RSS/Atom y avisa por correo si hay novedades.")
    ap.add_argument("--to", default="", help="destinatarios: nombres de la libreta o correos (',' o ';')")
    ap.add_argument("--n", type=int, default=3, help="novedades máximas por fuente (defecto 3)")
    ap.add_argument("--config", default=None, help="id de credencial SMTP guardada (por defecto, la predeterminada)")
    ap.add_argument("--dry-run", action="store_true", help="muestra el correo sin enviarlo")
    ap.add_argument("--init", action="store_true", help="(re)siembra el estado sin enviar correo")
    ap.add_argument("--list", action="store_true", help="lista las fuentes configuradas")
    ap.add_argument("--add-feed", metavar="URL", help="añade una fuente (el nombre se deduce del feed)")
    ap.add_argument("--name", default="", help="nombre para --add-feed (opcional)")
    ap.add_argument("--remove-feed", metavar="URL", help="elimina una fuente")
    ap.add_argument("--feeds", default="",
                    help="añade fuentes antes de comprobar (URLs separadas por ',' o ';')")
    args = ap.parse_args()

    cfg = load_config()

    if args.list:
        if not cfg["feeds"]:
            print("(sin fuentes — usa --add-feed)")
        for f in cfg["feeds"]:
            print(f"  · {f.get('name','?')}: {f['url']}")
        return 0

    if args.add_feed:
        url = args.add_feed.strip()
        if not url.startswith(("http://", "https://")):
            print("✗ La URL debe empezar por http(s)://")
            return 1
        if any(f["url"] == url for f in cfg["feeds"]):
            print("• Ya estaba en la lista.")
            return 0
        _, titulo, items, err = check_feed({"name": args.name or url, "url": url})
        if err:
            print(f"✗ No se pudo leer el feed: {err}")
            return 1
        cfg["feeds"].append({"name": args.name or titulo or url, "url": url})
        save_config(cfg)
        print(f"✓ Añadida «{cfg['feeds'][-1]['name']}» ({len(items)} entradas)")
        return 0

    if args.remove_feed:
        url = args.remove_feed.strip()
        antes = len(cfg["feeds"])
        cfg["feeds"] = [f for f in cfg["feeds"] if f["url"] != url]
        save_config(cfg)
        # Limpia también el estado de esa fuente (no dejar listas "seen"
        # huérfanas en rss_watch_state.json).
        state = load_state()
        if url in state["feeds"]:
            del state["feeds"][url]
            save_state(state)
        print("✓ Eliminada." if len(cfg["feeds"]) < antes else "• No estaba en la lista.")
        return 0

    if args.feeds.strip():
        added = []
        for tok in re.split(r"[;,\n]", args.feeds):
            tok = tok.strip()
            if not tok:
                continue
            if not tok.startswith(("http://", "https://")):
                print(f"✗ URL inválida (se ignora): {tok}")
                continue
            if any(f["url"] == tok for f in cfg["feeds"]):
                print(f"• Ya estaba en la lista: {tok}")
                continue
            _, titulo, n_items, err = check_feed({"name": tok, "url": tok})
            if err:
                print(f"⚠ {tok}: no legible por ahora ({err}) — se añade igualmente")
            else:
                print(f"✓ Leída «{titulo}» ({n_items} entradas)")
            cfg["feeds"].append({"name": titulo or tok, "url": tok})
            added.append(tok)
        if added:
            save_config(cfg)
            print(f"✓ Añadidas {len(added)} fuente(s) a config/rss_watch.json")

    if not cfg["feeds"]:
        print("✗ No hay fuentes configuradas (config/rss_watch.json). Usa --add-feed URL")
        return 1

    n = max(1, min(args.n, 20))
    state = load_state()

    with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(cfg["feeds"]))) as ex:
        resultados = list(ex.map(check_feed, cfg["feeds"]))

    novedades, avisos, sembradas, tocadas = [], [], [], 0
    for feed, titulo, items, err in resultados:
        url = feed["url"]
        st = state["feeds"].get(url)
        if err:
            avisos.append(f"{titulo}: feed inaccesible ({err})")
            continue
        tocadas += 1
        ids = [it["id"] for it in items]
        if st is None or args.init:
            state["feeds"][url] = {"seen": ids[-MAX_SEEN:]}
            if st is None:
                sembradas.append(titulo)
            continue
        vistos = set(st.get("seen") or [])
        nuevos = [it for it in items if it["id"] not in vistos][:n]
        if nuevos:
            novedades.append((titulo, nuevos))
        # registrar todos los ids actuales (para no re-avisar de viejos)
        st["seen"] = (st.get("seen") or []) + [i for i in ids if i not in vistos]
        state["feeds"][url] = st

    if tocadas == 0:
        print("✗ Ninguna fuente ha respondido:")
        for a in avisos:
            print(f"    ⚠ {a}")
        return 1

    if not args.dry_run:      # el dry-run no consume el estado: se puede repetir
        save_state(state)
    for t in sembradas:
        print(f"🌱 Sembrada «{t}» (primera consulta; no se envía correo)")

    if not novedades:
        print(f"✓ Sin novedades en {tocadas} fuente(s)." + (f" ⚠ {len(avisos)} con avisos" if avisos else ""))
        for a in avisos:
            print(f"    ⚠ {a}")
        return 0

    total = sum(len(it) for _, it in novedades)
    emails, nombres = resolve_recipients(args.to)
    if not emails:
        if not args.dry_run:
            print("✗ Indica --to (nombre de la libreta o correo).")
            return 1
        emails, nombres = ["(dry-run)"], {}
    nombre = next((nombres.get(e, "") for e in emails if nombres.get(e)), "")

    subject, plain, html = build_email(novedades, avisos, nombre)
    print(f"📰 {total} novedad(es) en {len(novedades)} fuente(s):")
    for fuente, items in novedades:
        print(f"  ▸ {fuente} ({len(items)})")
        for it in items:
            print(f"      · {it['title']}")

    if args.dry_run:
        print("\n─── VISTA PREVIA (no enviado) ───")
        print(f"Asunto: {subject}\n{plain}")
        return 0

    ok, msg = send_mail(",".join(emails), subject=subject, body=plain,
                        config_id=args.config, html=html)
    if ok:
        print(f"✓ Correo enviado a {', '.join(emails)}: {msg}")
        return 0
    print(f"✗ Error al enviar: {msg}")
    return 1


if __name__ == "__main__":
    sys.exit(main())

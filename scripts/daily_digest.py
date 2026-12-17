#!/usr/bin/env python3
"""daily_digest — digest personal por correo: agenda del día, titulares de
prensa, precio de BTC/ETH y previsión meteorológica.

Secciones del correo:
  1. Saludo personalizado ("¡Buenos días, <nombre>!") — el nombre se resuelve
     desde la libreta de contactos (config/contacts.json) a partir del correo
     o del nombre indicados en --to.
  2. 📅 Agenda de hoy — del calendario local (config/events.json): recordatorios
     one-shot que caen hoy (🟠) y cumpleaños de hoy (🎂). Solo se incluye si
     hay algo.
  3. 📰 Titulares — El País (ES), BBC Mundo (interna.) y los temáticos
     Ars Technica (tecnología) y Krebs on Security (ciberseguridad),
     con dedupe entre medios.
  4. ₿ Criptomonedas — BTC y ETH en EUR con variación 24h (CoinGecko).
  5. 🌤️ Clima — geocodificación de la ciudad + previsión de las horas que
     quedan de día, lluvia máx y amanecer/atardecer (Open-Meteo).

Todas las secciones son tolerantes a fallos: si una fuente falla, se sigue
con las demás (se indica ⚠ en el correo). El correo se envía con hb_mail.py
usando las credenciales SMTP guardadas (la contraseña nunca sale del servidor).

Uso:
    python3 scripts/daily_digest.py --to "m0th" --city Madrid
    python3 scripts/daily_digest.py --to a@x.com --city Valencia --n 3
    python3 scripts/daily_digest.py --to a@x.com --dry-run   # sin enviar

Parámetros:
    --to      destinatario: correo o nombre de la libreta (requerido; admite
              varios separados por coma/punto y coma; el SALUDO usa el primero)
    --city    ciudad para el clima (default: Madrid)
    --n       titulares por medio, 1-5 (default: 2)
    --config  id de credencial SMTP (opcional; vacío = la predeterminada)
    --dry-run imprime el correo en stdout en vez de enviarlo

Códigos de salida: 0 = enviado (o dry-run), 1 = error.
Solo biblioteca estándar: no necesita requests.
"""
import argparse
import concurrent.futures
import json
import os
import re
import sys
import time
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from datetime import datetime, timedelta
import html as html_mod

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from hb_mail import send_mail  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UA = {"User-Agent": "Mozilla/5.0 (compatible; HeartbeatDigest/1.0)"}

FEEDS = [
    ("El País", "https://feeds.elpais.com/mrss-s/pages/ep/site/elpais.com/portada"),
    ("BBC Mundo", "https://feeds.bbci.co.uk/mundo/rss.xml"),
    ("Ars Technica", "https://arstechnica.com/feed/"),
    ("Krebs on Security", "https://krebsonsecurity.com/feed/"),
]

MESES = ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio",
         "agosto", "septiembre", "octubre", "noviembre", "diciembre"]


# ── utilidades HTTP ──────────────────────────────────────────────────────────

def _get_json(url, params=None, timeout=12, intentos=2):
    """GET JSON con un reintento (Open-Meteo/CoinGecko fallan de forma
    transitoria a veces; un segundo intento evita secciones ⚠ espurias)."""
    if params:
        url = url + "?" + urllib.parse.urlencode(params)
    req = urllib.request.Request(url, headers=UA)
    last = None
    for i in range(max(1, intentos)):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return json.load(r)
        except Exception as e:
            last = e
            if i + 1 < intentos:
                time.sleep(1.5)
    raise last


def _get_text(url, timeout=10, intentos=2):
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
    """Colapsa espacios y elimina etiquetas HTML sueltas de los titulares."""
    s = re.sub(r"<[^>]+>", "", s or "")
    return re.sub(r"\s+", " ", s).strip()


# ── 1. saludo / destinatarios ────────────────────────────────────────────────

def load_contacts():
    try:
        with open(os.path.join(ROOT, "config", "contacts.json"), encoding="utf-8") as f:
            data = json.load(f)
        return data if isinstance(data, list) else []
    except (OSError, ValueError):
        return []


def resolve_recipients(raw):
    """Devuelve (emails: [str], nombres_por_email: {email: nombre}).
    Cada token de --to puede ser un correo exacto o un nombre de la libreta."""
    contacts = load_contacts()
    by_email = {c.get("email", "").lower(): c.get("name", "") for c in contacts if c.get("email")}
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
            emails.append(next(c["email"] for c in contacts if c.get("email", "").lower() == tok))
            names[emails[-1]] = by_email[tok] or tok
        elif tok in by_name:
            c = by_name[tok]
            emails.append(c["email"])
            names[c["email"]] = c.get("name", "")
        else:
            emails.append(tok)          # assume it is a raw email not in the notebook
            names[tok] = ""
    # dedup preservando orden
    seen, out = set(), []
    for e in emails:
        if e.lower() not in seen:
            seen.add(e.lower())
            out.append(e)
    return out, {e.lower(): names.get(e, "") for e in out}


def greeting(now, name):
    if now.hour < 14:
        sal = "Buenos días"
    elif now.hour < 21:
        sal = "Buenas tardes"
    else:
        sal = "Buenas noches"
    return f"¡{sal}, {name}! 👋" if name else f"¡{sal}! 👋"


# ── 2. agenda del día (config/events.json) ──────────────────────────────────

def agenda_hoy(now):
    """Recordatorios one-shot de hoy (🟠) y cumpleaños de hoy (🎂)."""
    try:
        with open(os.path.join(ROOT, "config", "events.json"), encoding="utf-8") as f:
            events = json.load(f)
    except (OSError, ValueError):
        return []
    lines = []
    for ev in events if isinstance(events, list) else []:
        try:
            if ev.get("kind") == "recordatorio":
                ms = ev.get("run_at_ms")
                if ms and datetime.fromtimestamp(ms / 1000).date() == now.date():
                    hora = datetime.fromtimestamp(ms / 1000).strftime("%H:%M")
                    extra = f" — {ev['notes']}" if ev.get("notes") else ""
                    lines.append(f"🟠 {hora}  {ev.get('title', '(sin título)')}{extra}")
            elif ev.get("kind") == "cumpleanos":
                if (ev.get("month"), ev.get("day")) == (now.month, now.day):
                    hora = f" (a las {ev['time_hhmm']})" if ev.get("time_hhmm") else ""
                    lines.append(f"🎂 Hoy es el cumpleaños de {ev.get('title', 'alguien')}{hora}")
        except (TypeError, ValueError, KeyError):
            continue
    return lines


def _resumen_tarea(t):
    """Resumen corto de una tarea para el digest: 🐍 script — dato clave."""
    if t.get("script"):
        label = f"🐍 {os.path.basename(str(t['script']))}"
        params = {
            p.get("name"): p.get("value")
            for p in (t.get("params") or []) if isinstance(p, dict)
        }
        detalle = params.get("subject") or params.get("url") or params.get("to") or ""
        return f"{label} — {detalle}" if detalle else label
    if t.get("command"):
        return f"💻 {str(t['command'])[:60]}"
    return f"📋 {t.get('task_id') or 'tarea'}"


def tareas_hoy(now):
    """One-shots (timer/datetime) de HOY, activas y SIN completar.
    Lee config/task_*.json directamente: el script no depende del servidor."""
    out = []
    try:
        nombres = os.listdir(os.path.join(ROOT, "config"))
    except OSError:
        return []
    for nombre in nombres:
        if not nombre.startswith("task_") or not nombre.endswith(".json"):
            continue
        try:
            with open(os.path.join(ROOT, "config", nombre), encoding="utf-8") as f:
                t = json.load(f)
        except (OSError, ValueError):
            continue
        if not isinstance(t, dict):
            continue
        if t.get("completed") or not t.get("enabled", True):
            continue
        if t.get("schedule_mode") not in ("timer", "datetime"):
            continue
        ms = t.get("run_at_ms")
        if not isinstance(ms, (int, float)):
            continue
        try:
            cuando = datetime.fromtimestamp(ms / 1000)
        except (ValueError, OverflowError, OSError):
            continue
        if cuando.date() != now.date():
            continue
        out.append((ms, f"⏱ {cuando.strftime('%H:%M')}  {_resumen_tarea(t)}"))
    out.sort(key=lambda x: x[0])
    return [linea for _, linea in out]


# ── 3. titulares RSS/Atom ────────────────────────────────────────────────────

def fetch_feed(item):
    """Devuelve (medio, [(titulo, enlace), …]) o (medio, None) si el feed falla."""
    medio, url = item
    try:
        xml_txt = _get_text(url)
        root = ET.fromstring(xml_txt)
        items = []
        # RSS 2.0: channel/item/{title,link} ; Atom: feed/entry/{title,link[@rel=alternate]}
        for it in root.iter("item"):
            t = it.findtext("title")
            if t and t.strip():
                link = (it.findtext("link") or "").strip()
                items.append((_clean(t), link if link.startswith("http") else ""))
        if not items:
            for it in root.iter():
                if it.tag.endswith("}entry") or it.tag == "entry":
                    title, link = "", ""
                    for ch in it:
                        tag = ch.tag.split("}")[-1]
                        if tag == "title" and (ch.text or "").strip():
                            title = ch.text
                        elif tag == "link":
                            href = (ch.get("href") or "").strip()
                            if href and (ch.get("rel") or "alternate") == "alternate" and not link:
                                link = href
                    if title.strip():
                        items.append((_clean(title), link if link.startswith("http") else ""))
        return medio, items
    except Exception:
        return medio, None


def titulares(n):
    """Devuelve (items, avisos): items=[{t,l,m}] con enlace, avisos=[str]."""
    out, avisos, vistos = [], [], set()
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(FEEDS)) as ex:
        resultados = list(ex.map(fetch_feed, FEEDS))
    for medio, items in resultados:
        if not items:
            avisos.append(f"⚠ {medio}: sin titulares (feed inaccesible)")
            continue
        for t, l in items[:n]:
            key = re.sub(r"[^a-z0-9]", "", t.lower())
            if key and key not in vistos:
                vistos.add(key)
                out.append({"t": t, "l": l, "m": medio})
    return out, avisos


# ── 4. criptomonedas (CoinGecko) ─────────────────────────────────────────────

def criptos():
    try:
        datos = _get_json(
            "https://api.coingecko.com/api/v3/simple/price",
            {"ids": "bitcoin,ethereum", "vs_currencies": "eur", "include_24hr_change": "true"},
        )
        lineas = []
        for sym, coin_id in (("₿", "bitcoin"), ("Ξ", "ethereum")):
            info = datos.get(coin_id) or {}
            precio = info.get("eur")
            if precio is None:
                continue
            cambio = info.get("eur_24h_change")
            suf = f" ({cambio:+.2f}%)" if isinstance(cambio, (int, float)) else ""
            lineas.append(f"{sym} {coin_id.capitalize()}: {precio:,.2f} €{suf}")
        return lineas or ["⚠ Sin datos de precio"]
    except Exception:
        return ["⚠ Criptomonedas: API no disponible"]


# ── 5. clima (Open-Meteo) ────────────────────────────────────────────────────

def geocodificar(ciudad):
    datos = _get_json(
        "https://geocoding-api.open-meteo.com/v1/search",
        {"name": ciudad, "count": 1, "language": "es"},
        timeout=10,
    )
    res = datos.get("results")
    if not res:
        raise ValueError(f"ciudad no encontrada: {ciudad}")
    loc = res[0]
    return loc["latitude"], loc["longitude"], loc.get("timezone") or "Europe/Madrid"


def obtener_meteo(lat, lon, tz):
    return _get_json(
        "https://api.open-meteo.com/v1/forecast",
        {
            "latitude": lat,
            "longitude": lon,
            "hourly": "temperature_2m,precipitation_probability,weather_code",
            "daily": "sunrise,sunset",
            "forecast_days": 5,
            "timezone": tz,
        },
        timeout=15,
    )


def _datos_clima(meteo, now):
    """De la respuesta de Open-Meteo saca (bloques, max_lluvia, amanecer, atardecer).
    La previsión cubre 5 días: bloques = [(etiqueta, temp, prob)] con las
    próximas 5 franjas cada 3h (las de mañana llevan su etiqueta) y
    max_lluvia = prob. máxima en las próximas 24 h."""
    hourly = meteo["hourly"]
    ahora = now.replace(minute=0, second=0, microsecond=0)
    pares = []
    for t, temp, prob in zip(
        hourly["time"], hourly["temperature_2m"], hourly["precipitation_probability"]
    ):
        hora = datetime.fromisoformat(t)
        if hora >= ahora:
            pares.append((hora, temp, prob))

    dias = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"]

    def etiqueta(h):
        if h.date() == ahora.date():
            return h.strftime("%H:%M")
        if h.date() == (ahora + timedelta(days=1)).date():
            return "mañana %s" % h.strftime("%H:%M")
        return "%s %s" % (dias[h.weekday()], h.strftime("%H:%M"))

    bloques = [
        (etiqueta(h), tp, p)
        for h, tp, p in pares if h.hour % 3 == 0
    ][:5]
    nums = [p for h, _, p in pares
            if h <= ahora + timedelta(hours=24) and isinstance(p, (int, float))]
    max_lluvia = max(nums) if nums else 0
    daily = meteo.get("daily") or {}
    amanecer = (daily.get("sunrise") or ["?"])[0][-5:]
    atardecer = (daily.get("sunset") or ["?"])[0][-5:]
    return bloques, max_lluvia, amanecer, atardecer


def _celda(txt, first=False):
    borde = "" if first else "border-bottom:1px solid #e3e5ee;"
    return f'<td style="padding:7px 12px;{borde}">{txt}</td>'


def clima_html_fragment(ciudad, bloques, max_lluvia, amanecer, atardecer):
    """Tabla de franjas horarias + resumen (los clientes de correo renders
    mejor <table> que <pre>: nada de 'texto citado'). La ciudad va como
    fila TÍTULO dentro de la tabla para que se vea el pronóstico de qué
    ciudad sea, sin depender de ningún <div> suelto."""
    titulo = (
        '<tr><td colspan="3" style="padding:8px 12px;background:#f2f4fa;'
        'font-weight:bold;font-size:14px;color:#0f3460;">'
        + "🌤️ Pronóstico — " + html_mod.escape(str(ciudad), quote=True)
        + "</td></tr>"
    )
    filas = []
    for hhmm, temp, prob in bloques:
        prob_s = f"{prob:.0f}%" if isinstance(prob, (int, float)) else "—"
        filas.append(
            "<tr>"
            + _celda(hhmm)
            + _celda(f"<b>{temp:.0f}°C</b>")
            + _celda(f'<span style="color:#1c64f2;">💧 {prob_s}</span>')
            + "</tr>"
        )
    cab = (
        titulo
        + '<tr style="background:#0f3460;color:#fff;">'
        '<th style="padding:7px 12px;text-align:left;">Hora</th>'
        '<th style="padding:7px 12px;text-align:left;">Temp</th>'
        '<th style="padding:7px 12px;text-align:left;">Lluvia</th>'
        "</tr>"
    )
    # El resumen viaja como fila PIE de la propia tabla: un <div> suelto
    # tras </table> algunos clientes lo renderizan como «texto citado».
    pie = [f"🌧 Prob. máx. de lluvia (próx. 24 h): {max_lluvia:.0f}%"]
    if amanecer != "?":
        pie.append(f"🌅 Amanecer: {amanecer}")
    if atardecer != "?":
        pie.append(f"🌇 Atardecer: {atardecer}")
    pie_fila = (
        '<tr><td colspan="3" style="padding:8px 12px;font-size:13px;color:#555;">'
        + " &nbsp;·&nbsp; ".join(pie) + "</td></tr>"
    ) if pie else ""
    if filas:
        return (
            '<table style="border-collapse:collapse;width:100%;font-size:14px;background:#fff;">'
            + cab + "".join(filas) + pie_fila + "</table>"
        )
    # Sin franjas: al menos el título con la ciudad + el resumen
    return ('<div style="font-size:13px;color:#555;">🌤️ Pronóstico — '
            + html_mod.escape(str(ciudad), quote=True) + " · "
            + " · ".join(pie) + "</div>")


def clima(ciudad, now):
    """Devuelve (lineas_texto, html_fragmento)."""
    try:
        lat, lon, tz = geocodificar(ciudad)
        meteo = obtener_meteo(lat, lon, tz)
        # now se compara contra horas locales de la zona pedida
        bloques, max_lluvia, amanecer, atardecer = _datos_clima(meteo, now)
        lineas = [f"🌤️ Pronóstico — {ciudad}"]
        for hhmm, temp, prob in bloques:
            prob_s = f"{prob:.0f}%" if isinstance(prob, (int, float)) else "—"
            lineas.append(f"   {hhmm}  {temp:.0f}°C  💧{prob_s}")
        lineas.append(f"   Probabilidad máxima de lluvia (próx. 24 h): {max_lluvia:.0f}%")
        if amanecer != "?" or atardecer != "?":
            lineas.append(f"   🌅 Amanecer: {amanecer}  ·  🌇 Atardecer: {atardecer}")
        return lineas, clima_html_fragment(ciudad, bloques, max_lluvia, amanecer, atardecer)
    except Exception as e:
        # dejar rastro del motivo (antes se tragaba el error en silencio y
        # el correo solo salía con el ⚠ genérico, sin saber por qué)
        detalle = "%s: %s" % (type(e).__name__, str(e))[:160]
        print("daily_digest: clima no disponible para '%s' (%s)"
              % (ciudad, detalle), file=sys.stderr)
        return (
            [f"🌤️ Pronóstico — {ciudad}", "   ⚠ Clima no disponible (%s)" % detalle],
            '<div style="color:#b00020;">⚠ Clima no disponible (%s)</div>'
            % html_mod.escape(detalle),
        )


# ── ensamblado y envío ────────────────────────────────────────────────────────

def _esc(s):
    return html_mod.escape(str(s), quote=True)


def build_html(now, nombre, agenda, items, avisos, cripto_lineas, clima_html):
    """Version HTML del digest (estilos en línea: los clientes de correo
    no soportan <style> ni hojas externas)."""
    secc = []

    def h3(txt):
        secc.append(
            '<h3 style="margin:22px 0 8px;color:#0f3460;font-size:15px;'
            f'border-bottom:2px solid #e94560;padding-bottom:4px;">{txt}</h3>'
        )

    if agenda:
        h3("📅 Agenda de hoy")
        secc.append("<ul style='margin:0;padding-left:18px;'>" + "".join(
            f'<li style="margin:4px 0;">{_esc(l)}</li>' for l in agenda) + "</ul>")

    h3("📰 Titulares")
    lis = [f'<li style="margin:4px 0;color:#b00020;">{_esc(a)}</li>' for a in avisos]
    for it in items:
        titulo = _esc(it["t"])
        if it["l"]:
            titulo = (
                f'<a href="{_esc(it["l"])}" style="color:#1a1a2e;text-decoration:none;'
                f'font-weight:600;">{titulo}</a>'
            )
        lis.append(
            f'<li style="margin:6px 0;">{titulo} '
            f'<span style="color:#888;font-size:12px;">({_esc(it["m"])})</span></li>'
        )
    secc.append("<ul style='margin:0;padding-left:18px;'>" + "".join(lis) + "</ul>")

    h3("₿ Criptomonedas")
    secc.append("<div style='font-size:15px;line-height:1.7;'>"
                + "<br>".join(_esc(l) for l in cripto_lineas) + "</div>")

    h3("🌤️ Clima")
    secc.append(clima_html)

    return (
        '<div style="max-width:640px;margin:0 auto;font-family:Segoe UI,Arial,Helvetica,sans-serif;color:#222;">'
        '<div style="background:#0f3460;color:#fff;padding:18px 22px;border-radius:10px 10px 0 0;">'
        f'<div style="font-size:20px;font-weight:bold;">☀️ Tu digest — {now.day} de {MESES[now.month - 1]} de {now.year}</div>'
        f'<div style="opacity:.85;font-size:13px;margin-top:4px;">{_esc(greeting(now, nombre))}</div>'
        "</div>"
        '<div style="border:1px solid #e3e5ee;border-top:none;padding:18px 22px;'
        'border-radius:0 0 10px 10px;background:#fff;">'
        + "".join(secc) +
        '<div style="margin-top:24px;color:#aaa;font-size:12px;">— Heartbeat 💓</div>'
        "</div></div>"
    )


def build_email(now):
    """Devuelve (destinatarios, cuerpo_texto, cuerpo_html)."""
    emails, names = RESOLVE_TO  # set in main; (lista, {email_lower: nombre})
    primero = emails[0] if emails else ""
    nombre = names.get(primero.lower(), "") if primero else ""

    agenda = agenda_hoy(now) + tareas_hoy(now)
    items, avisos = titulares(N_TITULARES)
    cripto_lineas = criptos()
    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as ex:
        futuro_clima = ex.submit(clima, CIUDAD, now)
    clima_lineas, clima_html = futuro_clima.result()

    # ── versión texto plano (fallback del multipart/alternative) ──
    secciones = [greeting(now, nombre)]
    if agenda:
        secciones.append("━━ 📅 AGENDA DE HOY ━━")
        secciones.extend("  " + l for l in agenda)
    secciones.append("━━ 📰 TITULARES ━━")
    secciones.extend(avisos)
    secciones.extend(f"• {it['t']}  ({it['m']})" for it in items)
    secciones.append("━━ ₿ CRIPTOMONEDAS ━━")
    secciones.extend(cripto_lineas)
    secciones.append("━━ 🌤️ CLIMA ━━")
    secciones.extend(clima_lineas)
    secciones.append("— Heartbeat 💓")

    html_body = build_html(now, nombre, agenda, items, avisos, cripto_lineas, clima_html)
    return ", ".join(emails), "\n".join(secciones), html_body


RESOLVE_TO = ([], {})
N_TITULARES = 2
CIUDAD = "Madrid"


def main():
    global N_TITULARES, CIUDAD, RESOLVE_TO
    ap = argparse.ArgumentParser(description="Digest diario por correo (heartbeat).")
    ap.add_argument("--to", required=True, help="destinatario(s): correo o nombre de la libreta")
    ap.add_argument("--city", default="Madrid", help="ciudad para el clima (default: Madrid)")
    ap.add_argument("--n", default="5", help="titulares por medio 1-5 (default: 5)")
    ap.add_argument("--config", default="", help="id de credencial SMTP (opcional)")
    ap.add_argument("--dry-run", action="store_true", help="imprimir sin enviar")
    args = ap.parse_args()

    if not args.to.strip():
        print("error: --to vacío", file=sys.stderr)
        return 1
    CIUDAD = args.city.strip() or "Madrid"
    try:
        N_TITULARES = max(1, min(5, int(args.n)))
    except ValueError:
        N_TITULARES = 2
    RESOLVE_TO = resolve_recipients(args.to)
    if not RESOLVE_TO[0]:
        print("error: no se entendió --to", file=sys.stderr)
        return 1

    now = datetime.now()
    to, body, html_body = build_email(now)
    subject = f"☀️ Tu digest — {now.day} de {MESES[now.month - 1]} de {now.year}"

    if args.dry_run:
        print(body)
        print(f"dry-run: {subject} → {to} (HTML: {len(html_body)} bytes)")
        return 0

    ok, msg = send_mail(to=to, subject=subject, body=body,
                        config_id=args.config or None, html=html_body)
    print(msg if ok else f"error: {msg}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())

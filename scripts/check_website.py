#!/usr/bin/env python3
"""Verifica el estado de conexión a un sitio web (tarea de consola Heartbeat).

Contrato de las tareas script (2026-12-15):
  * exit 0  -> el sitio responde OK
  * exit !=0 -> fallo (sin conexión, DNS, timeout, HTTP >= 500, ...)
  * imprime UN mensaje corto de resultado en la primera línea.

Uso:  python3 check_website.py --url https://ejemplo.com [--timeout 10]

Solo biblioteca estándar: puede ejecutarse con cualquier python3.
"""
import argparse
import sys
import time
import urllib.error
import urllib.request


def main() -> int:
    ap = argparse.ArgumentParser(description="Verifica la conexión a un sitio web")
    ap.add_argument("--url", required=True, help="URL del sitio (http/https)")
    ap.add_argument("--timeout", type=float, default=10.0, help="segundos de espera (def 10)")
    args = ap.parse_args()

    url = args.url.strip()
    if not url:
        print("URL vacía", file=sys.stderr)
        return 2
    if not url.startswith(("http://", "https://")):
        url = "https://" + url

    req = urllib.request.Request(url, method="GET", headers={"User-Agent": "Heartbeat/1.0 (task checker)"})
    t0 = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=args.timeout) as resp:
            ms = int((time.monotonic() - t0) * 1000)
            code = resp.getcode()
            if 200 <= code < 400:
                print(f"sitio OK — HTTP {code} en {ms} ms ({url})")
                return 0
            print(f"sitio FALLÓ — HTTP {code} en {ms} ms ({url})")
            return 1
    except urllib.error.HTTPError as e:
        ms = int((time.monotonic() - t0) * 1000)
        print(f"sitio FALLÓ — HTTP {e.code} en {ms} ms ({url})")
        return 1
    except urllib.error.URLError as e:
        ms = int((time.monotonic() - t0) * 1000)
        reason = getattr(e, "reason", e)
        print(f"sitio FALLÓ — {type(reason).__name__}: {reason} ({url})")
        return 1
    except Exception as e:  # timeout, conexión Rechazada, etc.
        ms = int((time.monotonic() - t0) * 1000)
        print(f"sitio FALLÓ — {type(e).__name__}: {e} ({url})")
        return 1


if __name__ == "__main__":
    sys.exit(main())

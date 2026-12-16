#!/usr/bin/env python3
"""YouTube Subtitle Downloader Module for Heartbeat Pipeline.

Handles downloading only subtitles from YouTube videos, preferring English,
skipping auto-generated and translated subtitles.
"""

import argparse
import json
import os
import sys
from pathlib import Path
from typing import Optional


def default_output_dir() -> str:
    """Default download location: <project_root>/downloads/subtitles.

    Keeps everything inside ~/heartbeat (override with HEARTBEAT_HOME).
    """
    root = os.environ.get('HEARTBEAT_HOME') or os.path.join(
        os.path.expanduser('~'), 'heartbeat')
    return os.path.join(root, 'downloads', 'subtitles')


def get_video_id(url: str) -> str:
    """Extract video ID from various YouTube URL formats."""
    import re
    
    patterns = [
        r'(?:youtube\.com\/watch\?v=)([a-zA-Z0-9_-]{11})',
        r'(?:youtube\.com\/shorts\/)([a-zA-Z0-9_-]{11})',
        r'(?:youtu\.be\/)([a-zA-Z0-9_-]{11})',
        r'(?:youtube\.com\/embed\/)([a-zA-Z0-9_-]{11})',
        r'(?:youtube\.com\/v\/)([a-zA-Z0-9_-]{11})',
    ]
    
    for pattern in patterns:
        match = re.search(pattern, url)
        if match:
            return match.group(1)
    
    if len(url) == 11 and url.isalnum():
        return url
    
    raise ValueError(f"Could not extract video ID from: {url}")


def cookie_file() -> Optional[str]:
    """Ruta a cookies.txt de YouTube si está disponible, si no None.

    Orden de búsqueda:
      1. $HEARTBEAT_YTDLP_COOKIEFILE
      2. <proyecto>/config/cookies.txt  (HEARTBEAT_PROJECT_ROOT si existe,
         si no se deduce de la ubicación de este módulo: pipeline/../config)

    Formato Netscape (el que exportan las extensiones tipo
    "Get cookies.txt LOCALLY"). Usar las cookies de una sesión logueada
    ayuda a YouTube a no tratar el tráfico como anónimo: menos HTTP 429
    y menos bot-checks.
    """
    p = os.environ.get('HEARTBEAT_YTDLP_COOKIEFILE')
    if not p:
        root = os.environ.get('HEARTBEAT_PROJECT_ROOT')
        if not root:
            root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        p = os.path.join(root, 'config', 'cookies.txt')
    return p if os.path.isfile(p) else None


def download_subtitles(video_url: str, output_dir: Optional[str] = None,
                       prefer_lang: str = "en", skip_auto: bool = False,
                       format: str = "srt") -> dict:
    """Download subtitles for a YouTube video.

    Args:
        video_url: YouTube URL or video ID
        output_dir: Directory to save subtitle files
        prefer_lang: Preferred subtitle language code (e.g., 'en', 'es')
        skip_auto: If True, skip auto-generated subtitles
        format: Output subtitle format ('srt', 'vtt', 'json', 'txt')

    Returns:
        dict with download results and metadata

    Nota: stdout queda reservado al JSON que parsea el pipeline de Rust;
    todos los diagnostics van a stderr.
    """
    output_dir = output_dir or default_output_dir()

    def _result(**overrides):
        """Build a COMPLETE result dict (all keys always present).

        The Rust side deserializes this into DownloadResult; partial JSON on
        the error path used to fail deserialization and surfaced as the
        useless generic "Failed to parse result".
        """
        base = {
            'success': False,
            'video_id': None,
            'title': None,
            'subtitle_path': None,
            'language': prefer_lang,
            'format': format,
            'size_kb': None,
            'error': None,
        }
        base.update(overrides)
        return base

    try:
        from yt_dlp import YoutubeDL

        video_id = get_video_id(video_url)
        Path(output_dir).mkdir(parents=True, exist_ok=True)

        ydl_opts = {
            # CRÍTICO: sin skip_download, extract_info(download=True) se lleva
            # también el VÍDEO completo (se observó un .webm de 546 MB en
            # downloads/subtitles/). Con skip_download+subs solo se escriben
            # los archivos de subtítulos.
            'skip_download': True,
            'writesubtitles': True,               # manual subtitles
            'writeautomaticsub': not skip_auto,   # auto-generated (nombre correcto de la opcion yt-dlp)
            'subtitleslangs': [prefer_lang],      # prefer specific language
            'subtitlesformat': format,            # output format
            'skip_unavailable_fragments': True,
            'quiet': True,
            'no_warnings': True,
            'noprogress': True,
            'extractor_retries': 3,
            'fragment_retries': 3,
            'retries': 3,
            'jsruntimes': [{'node': '/usr/bin/node'}],
            # Nombre basado en el TÍTULO del vídeo (truncado a 150 bytes);
            # antes se usaba el id. yt-dlp sanitiza los caracteres problemáticos.
            'outtmpl': os.path.join(output_dir, '%(title).150B.%(ext)s'),
        }

        print(f"🎬 Video ID: {video_id}", file=sys.stderr)
        print(f"⏱️  Downloading subtitles ({prefer_lang}/{format})...", file=sys.stderr)

        # YouTube aggressively rate-limits (HTTP 429) bursty anonymous traffic.
        # Retry a couple of times with backoff before giving up.
        import time
        info = None
        base = None  # ruta base del fichero escrito, resuelta con ydl.prepare_filename
        last_err = None
        for attempt, delay in enumerate((0, 6, 18)):
            if delay:
                print(f"↻ Reintentando ({attempt}/2) tras {delay}s…", file=sys.stderr)
                time.sleep(delay)
            try:
                cf = cookie_file()
                if cf:
                    ydl_opts['cookiefile'] = cf
                    print(f"🍪 Using cookies: {cf}", file=sys.stderr)

                with YoutubeDL(ydl_opts) as ydl:
                    info = ydl.extract_info(video_url, download=True)
                    if info:
                        base, _ = os.path.splitext(ydl.prepare_filename(info))
                last_err = None
                break
            except Exception as e:
                last_err = e
                if '429' not in str(e) and 'rate' not in str(e).lower():
                    break  # error no relacionado con rate-limit: no reintentar

        if info is None:
            msg = str(last_err)
            if '429' in msg or 'rate' in msg.lower():
                msg = ('YouTube está limitando las peticiones (HTTP 429). '
                       'Espera 1-2 minutos y vuelve a intentarlo.')
            return _result(error=msg)

        if not info:
            return _result(video_id=video_id, error='Could not fetch video info')

        title = info.get('title', '')
        avail = sorted((info.get('subtitles') or {}).keys())
        auto = sorted((info.get('automatic_captions') or {}).keys())

        print(f"📝 Manual subs: {', '.join(avail) if avail else '(none)'}", file=sys.stderr)
        if auto:
            print(f"⚠️  Auto captions: {', '.join(auto[:10])}{'...' if len(auto) > 10 else ''}", file=sys.stderr)

        # Find the file yt-dlp wrote (naming: {title}.{lang}.{ext}; fallback legacy {id}...)
        import glob
        # glob.escape: los títulos pueden contener [] * ? (caracteres mágicos de glob)
        pats = []
        if base:
            b = glob.escape(base)
            pats += [f'{b}.{prefer_lang}.{format}', f'{b}*.{format}']
        pats += [f'{video_id}.{prefer_lang}.{format}', f'{video_id}*.{format}']
        for pat in pats:
            for filepath in sorted(glob.glob(os.path.join(output_dir, pat))):
                if os.path.isfile(filepath) and os.path.getsize(filepath) > 0:
                    size_kb = os.path.getsize(filepath) / 1024
                    print(f"✅ Subtitle saved to: {filepath}", file=sys.stderr)
                    return _result(
                        success=True,
                        video_id=video_id,
                        title=title,
                        subtitle_path=filepath,
                        size_kb=round(size_kb, 1),
                    )

        return _result(
            video_id=video_id, title=title,
            error=f'No subtitles found for language "{prefer_lang}" '
                  f'(manual: {len(avail)}, auto: {len(auto)} disponibles)')

    except ImportError:
        return _result(error='yt-dlp is not installed. Run: pip install yt-dlp')
    except Exception as e:
        return _result(error=str(e))


def list_available_subtitles(video_url: str) -> dict:
    """List all available subtitles for a video without downloading."""
    try:
        from yt_dlp import YoutubeDL
        
        video_id = get_video_id(video_url)
        
        ydl_opts = {
            'skip_download': True,
            'quiet': True,
        }

        cf = cookie_file()
        if cf:
            ydl_opts['cookiefile'] = cf
            print(f"🍪 Using cookies: {cf}", file=sys.stderr)

        with YoutubeDL(ydl_opts) as ydl:
            info = ydl.extract_info(video_url, download=False)
            
            if not info:
                return {'success': False, 'error': 'Could not fetch video info'}
            
            result = {
                'success': True,
                'video_id': video_id,
                'title': info.get('title', ''),
                'available_subtitles': {},
                'auto_generated_captions': {}
            }
            
            # Regular subtitles (user-provided)
            if 'subtitles' in info:
                result['available_subtitles'] = {
                    lang: [f['ext'] for f in formats]
                    for lang, formats in info['subtitles'].items()
                }
            
            # Auto-generated captions
            if 'automatic_captions' in info:
                result['auto_generated_captions'] = {
                    lang: [f['ext'] for f in formats]
                    for lang, formats in info['automatic_captions'].items()
                }
            
            return result
    
    except Exception as e:
        return {'success': False, 'error': str(e)}


def create_schedule_task(video_url: str, prefer_lang: str = "en",
                        interval_minutes: int = 60, output_dir: Optional[str] = None) -> dict:
    output_dir = output_dir or default_output_dir()
    """Create a scheduled task entry for periodic subtitle download.
    
    Returns a schedule config that can be read by the heartbeat scheduler.
    """
    video_id = get_video_id(video_url)
    
    schedule = {
        'task_id': f'subtitle_{video_id}',
        'type': 'youtube_subtitle_download',
        'video_url': video_url,
        'video_id': video_id,
        'prefer_lang': prefer_lang,
        'skip_auto': True,
        'format': 'srt',
        'output_dir': output_dir,
        'interval_minutes': interval_minutes,
        'enabled': True,
        'last_run': None,
        'next_run': None
    }
    
    # Save schedule config
    config_path = Path('/home/josedz/heartbeat/config')
    config_path.mkdir(parents=True, exist_ok=True)
    
    config_file = config_path / f'schedule_{video_id}.json'
    with open(config_file, 'w') as f:
        json.dump(schedule, f, indent=2)
    
    schedule['config_path'] = str(config_file)
    schedule['enabled'] = True
    
    print(f"📅 Scheduled task created:")
    print(f"   Task ID: {schedule['task_id']}")
    print(f"   Interval: every {interval_minutes} minutes")
    print(f"   Config: {config_file}")
    
    return schedule


def main():
    """CLI entry point."""
    parser = argparse.ArgumentParser(description='YouTube Subtitle Downloader for Heartbeat')
    subparsers = parser.add_subparsers(dest='command', help='Command to execute')
    
    # Download command
    dl_parser = subparsers.add_parser('download', help='Download subtitles')
    dl_parser.add_argument('url', help='YouTube URL or video ID')
    dl_parser.add_argument('-l', '--lang', default='en', help='Preferred language (default: en)')
    dl_parser.add_argument('-o', '--output', default=default_output_dir(), help='Output directory')
    dl_parser.add_argument('--include-auto', action='store_true', help='Include auto-generated subtitles')
    dl_parser.add_argument('-f', '--format', default='srt', choices=['srt', 'vtt', 'json', 'txt'])
    
    # List command
    list_parser = subparsers.add_parser('list', help='List available subtitles')
    list_parser.add_argument('url', help='YouTube URL or video ID')
    
    # Schedule command
    sched_parser = subparsers.add_parser('schedule', help='Create scheduled download task')
    sched_parser.add_argument('url', help='YouTube URL or video ID')
    sched_parser.add_argument('-l', '--lang', default='en', help='Preferred language (default: en)')
    sched_parser.add_argument('-i', '--interval', type=int, default=60, help='Interval in minutes (default: 60)')
    sched_parser.add_argument('-o', '--output', default=default_output_dir(), help='Output directory')
    
    args = parser.parse_args()
    
    if args.command == 'download':
        result = download_subtitles(
            video_url=args.url,
            output_dir=args.output,
            prefer_lang=args.lang,
            skip_auto=not args.include_auto,
            format=args.format
        )
        print(json.dumps(result, indent=2))
    
    elif args.command == 'list':
        result = list_available_subtitles(args.url)
        print(json.dumps(result, indent=2))
    
    elif args.command == 'schedule':
        result = create_schedule_task(
            video_url=args.url,
            prefer_lang=args.lang,
            interval_minutes=args.interval,
            output_dir=args.output
        )
        print(json.dumps(result, indent=2))
    
    else:
        parser.print_help()


if __name__ == '__main__':
    main()

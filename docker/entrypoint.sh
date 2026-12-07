#!/bin/sh
# Runs nginx (panel + /backend/ proxy) and the Lynx bot in one container, under tini.
# SIGTERM stops the bot first (it saves sessions and leaves voice channels), then nginx.
# If either process dies, the container exits so Docker can restart it.
set -eu

# nginx proxies /backend/ to 127.0.0.1:4000, so the bot's HTTP server must listen there whatever
# the env file says (HTTP_HOST / HTTP_PORT only matter when running the binary without Docker).
export HTTP_HOST=127.0.0.1 HTTP_PORT=4000
# Same for the admin listener: nginx serves the admin UI on 8081 and proxies only its /api/ to
# 127.0.0.1:4001. It is never bound to another interface inside the image.
export ADMIN_HTTP_HOST=127.0.0.1 ADMIN_HTTP_PORT=4001
unset ADMIN_WEB_DIR

# Trusted front proxy (nginx.conf includes this file). TRUSTED_PROXIES: comma-separated addresses
# or CIDRs of the reverse proxy in front of this container (Nginx Proxy Manager, Traefik,
# Cloudflare...). Only requests arriving from them may say who the client is, through
# REAL_IP_HEADER (default X-Forwarded-For; CF-Connecting-IP behind Cloudflare). Unset: the
# connecting address is the client, and forwarded headers are ignored.
REALIP_CONF=/tmp/nginx-realip.conf
: > "$REALIP_CONF"
if [ -n "${TRUSTED_PROXIES:-}" ]; then
    for cidr in $(echo "$TRUSTED_PROXIES" | tr ',' ' '); do
        case "$cidr" in
            *[!0-9A-Fa-f:./]*) echo "[entrypoint] invalid TRUSTED_PROXIES entry: $cidr" >&2; exit 1 ;;
        esac
        echo "set_real_ip_from $cidr;" >> "$REALIP_CONF"
    done
    header="${REAL_IP_HEADER:-X-Forwarded-For}"
    case "$header" in
        ''|*[!A-Za-z0-9-]*) echo "[entrypoint] invalid REAL_IP_HEADER: $header" >&2; exit 1 ;;
    esac
    echo "real_ip_header $header;" >> "$REALIP_CONF"
    echo "real_ip_recursive on;" >> "$REALIP_CONF"
fi

# Access log in the bot's own layout and colours (tracing's default format): dim time, coloured
# level, dim target, italic field names. nginx.conf includes this file; the escape bytes live here
# so the config itself holds no control characters.
LOG_CONF=/tmp/nginx-log.conf
LOG_FMT='@D$log_time@R @L @Dnginx@R@D:@R $request_method $uri @Istatus@R@D=@R$status @Ibytes@R@D=@R$body_bytes_sent @Itook@R@D=@R${request_time}s'
ESC=$(printf '\033')
log_format() { # $1: the level exactly as tracing prints it, colour included
    printf '%s' "$LOG_FMT" | sed -e "s/@L/$1/" -e "s/@D/${ESC}[2m/g" -e "s/@I/${ESC}[3m/g" -e "s/@R/${ESC}[0m/g"
}
{
    printf "log_format lynx_warn '%s';\n" "$(log_format "${ESC}[33m WARN${ESC}[0m")"
    printf "log_format lynx_error '%s';\n" "$(log_format "${ESC}[31mERROR${ESC}[0m")"
    echo 'access_log /dev/stdout lynx_warn if=$log_warn;'
    echo 'access_log /dev/stdout lynx_error if=$log_error;'
} > "$LOG_CONF"

# UTC like the bot's own timestamps, whatever TZ the container got (TZ only sets the default of
# the update schedule's time zone for the bot).
TZ=UTC nginx -c /etc/nginx/nginx.conf -g 'daemon off;' &
NGINX_PID=$!

/app/lynx &
LYNX_PID=$!

stop() {
    kill -TERM "$LYNX_PID" 2>/dev/null || true
    wait "$LYNX_PID" 2>/dev/null || true
    kill -TERM "$NGINX_PID" 2>/dev/null || true
    wait "$NGINX_PID" 2>/dev/null || true
}

trap 'stop; exit 0' TERM INT

while kill -0 "$LYNX_PID" 2>/dev/null && kill -0 "$NGINX_PID" 2>/dev/null; do
    sleep 1
done

echo "[entrypoint] a process exited unexpectedly, stopping the container" >&2
stop
exit 1

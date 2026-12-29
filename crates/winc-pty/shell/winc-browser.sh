#!/bin/sh
# 远端终端的 $BROWSER 助手：把网址经 OSC 777 发回本机 winc 打开，回环地址自动转发端口。

LC_ALL=C
set -f

if [ -z "${WINC_BROWSER_NONCE-}" ]; then
  printf '%s\n' 'winc-browser: missing terminal session token' >&2
  exit 1
fi

if [ "${1-}" = '--' ]; then
  shift
fi

if [ "$#" -eq 0 ]; then
  printf '%s\n' 'Usage: winc-browser <url> ...'
  exit 0
fi

# C 区域设置下按字节匹配。先排除 C1 控制字符、非 ASCII 空白、过长编码、
# 代理码点和超过 U+10FFFF 的编码，再逐个检查多字节序列。
_winc_utf8() {
  for pattern in $(printf '\302[\200-\240] \341\232\200 \342\200[\200-\212\250\251\257] \342\201\237 \343\200\200
\340[\200-\237] \355[\240-\277] \360[\200-\217] \364[\220-\277]'); do
    case $1 in *$pattern*) return 1 ;; esac
  done

  tail=$(printf '[\200-\277]')
  two=$(printf '[\302-\337]')$tail
  three=$(printf '[\340-\357]')$tail$tail
  four=$(printf '[\360-\364]')$tail$tail$tail
  rest=$1
  while [ -n "$rest" ]; do
    case $rest in
      [[:print:]]*) rest=${rest#"${rest%%[![:print:]]*}"} ;;
      $two*) rest=${rest#??} ;;
      $three*) rest=${rest#???} ;;
      $four*) rest=${rest#????} ;;
      *) return 1 ;;
    esac
  done
}

# 用分隔符拆成字段，一次 printf 批量转义。set -f 防止字段里的通配符展开为文件名。
# 追加一个分隔符保留末尾的空字段，最后去掉多写的一组转义。
_winc_escape() {
  # shellcheck disable=SC2086,SC2059
  encoded=$(IFS=$1; printf "%s%%$2" $encoded$IFS) || return 1
  encoded=${encoded%"%$2"}
}

# 和 is_remote_open_url 一样按字节限制长度。HTTP 的主机部分不能为空。
_winc_urlencode() {
  [ "${#1}" -le 2048 ] || return 1
  case $1 in
    *[[:cntrl:][:space:]]*|*'"'*|*\\*) return 1 ;;
    [Hh][Tt][Tt][Pp]://[!/?#]*|[Hh][Tt][Tt][Pp][Ss]://[!/?#]*) ;;
    [Mm][Aa][Ii][Ll][Tt][Oo]:?*) ;;
    *) return 1 ;;
  esac
  case $1 in *[![:print:]]*) _winc_utf8 "$1" || return 1 ;; esac

  # OSC 用分号分隔参数，接收端解码一次百分号转义。
  encoded=$1
  case $encoded in *%*) _winc_escape '%' 25 || return 1 ;; esac
  case $encoded in *';'*) _winc_escape ';' 3B || return 1 ;; esac
  return 0
}

code=0
for url in "$@"; do
  if ! _winc_urlencode "$url"; then
    printf '%s\n' 'winc-browser: invalid url' >&2
    code=1
  elif ! {
    printf '\033]777;winc-open-url;nonce=%s;%s\007' "$WINC_BROWSER_NONCE" "$encoded" >/dev/tty
  } 2>/dev/null; then
    printf '%s\n' 'winc-browser: terminal is not attached' >&2
    code=1
  fi
done
exit "$code"

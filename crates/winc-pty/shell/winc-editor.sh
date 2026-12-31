#!/bin/sh
# 远端 GIT_EDITOR 和 `winc --wait` 助手脚本：向终端发送带随机数的打开请求，经独占 FIFO
# 等待对应标签全部关闭后再返回（正常关闭返回 0，超时、断开或参数无效返回 1）。
nonce=${WINC_EDITOR_NONCE-}
unset WINC_EDITOR_NONCE
case $nonce in ''|*[!0-9a-f]*) exit 1 ;; esac

# 逐字节百分号编码，避免路径中的分号、逗号、冒号或百分号改变 OSC 字段边界。
urlencode() {
    bytes=$(printf '%s' "$1" | od -An -v -tx1) || return 1
    reply=
    for byte in $bytes; do reply=$reply%$byte; done
}

# 解析正整数（去掉前导零，限制在 18 位十进制数以内）。
parse_number() {
    case $1 in ''|*[!0-9]*) return 1 ;; esac
    num=${1#"${1%%[!0]*}"}
    [ -n "$num" ] && [ ${#num} -le 18 ] || return 1
    printf '%s' "$num"
}

# 将可能尚不存在的路径解析为规范绝对路径，不依赖 realpath 或 readlink -f。
resolve_path() {
    target=$1
    case $target in
        '~') target=$HOME ;;
        '~/'*) target=$HOME${target#\~} ;;
    esac
    case $target in
        /*) ;;
        *) target=$PWD/$target ;;
    esac
    ancestor=$target rest=
    while [ ! -d "$ancestor" ]; do
        rest=/${ancestor##*/}$rest
        ancestor=${ancestor%/*}
        ancestor=${ancestor:-/}
    done
    # 末尾的 `.` 保留命令替换会删去的换行。
    resolved=$(CDPATH='' cd -P -- "$ancestor" >/dev/null 2>&1 && pwd -P && printf .) || return 1
    nl=$(printf '\n.')
    resolved=${resolved%"$nl"}
    while [ -n "$rest" ]; do
        rest=${rest#/}
        part=${rest%%/*}
        rest=${rest#"$part"}
        case $part in
            ''|.) ;;
            ..) resolved=${resolved%/*}; resolved=${resolved:-/} ;;
            *) resolved=${resolved%/}/$part ;;
        esac
    done
    case $resolved in *[[:cntrl:]]*) return 1 ;; esac
    printf '%s' "$resolved"
}

goto=0
default_line=0
end_opts=0
targets=
count=0
for arg in "$@"; do
    if [ "$end_opts" -eq 0 ]; then
        case $arg in
            --) end_opts=1; continue ;;
            -w|--wait) continue ;;
            -g|--goto) goto=1; continue ;;
            +[0-9]*)
                if [ ! -e "$arg" ]; then
                    if n=$(parse_number "${arg#+}"); then
                        default_line=$n
                        continue
                    fi
                fi
                ;;
            -*)
                printf 'winc: unknown option: %s\n' "$arg" >&2
                exit 1
                ;;
        esac
    fi
    case $arg in
        ''|*[[:cntrl:]]*)
            printf 'winc: invalid path\n' >&2
            exit 1
            ;;
    esac
    target=$arg line=$default_line col=0
    if [ "$goto" -eq 1 ] && [ ! -e "$target" ]; then
        case $target in
            *:*)
                prefix=${target%:*}
                if [ -n "$prefix" ] && n=$(parse_number "${target##*:}"); then
                    target=$prefix line=$n
                    case $prefix in
                        *:*)
                            prefix2=${prefix%:*}
                            if [ -n "$prefix2" ] && n=$(parse_number "${prefix##*:}"); then
                                target=$prefix2 col=$line line=$n
                            fi
                            ;;
                    esac
                fi
                ;;
        esac
    fi
    case $target in
        */)
            printf 'winc: no such file: %s\n' "$arg" >&2
            exit 1
            ;;
    esac
    resolved=$(resolve_path "$target") || {
        printf 'winc: could not resolve: %s\n' "$arg" >&2
        exit 1
    }
    if [ -d "$resolved" ]; then
        printf 'winc: cannot wait on directory: %s\n' "$arg" >&2
        exit 1
    fi
    urlencode "$resolved" || exit 1
    entry=$line:$col:$reply
    if [ -z "$targets" ]; then
        targets=$entry
    else
        targets=$targets,$entry
    fi
    count=$((count + 1))
    if [ "$count" -gt 64 ]; then
        printf 'winc: too many files\n' >&2
        exit 1
    fi
done

if [ "$count" -eq 0 ]; then
    printf '%s\n' 'Usage: winc --wait [-g] <file[:line[:col]]> ...' >&2
    exit 1
fi

umask 077
case ${TMPDIR-} in *[[:cntrl:]]*) exit 1 ;; esac
CDPATH='' cd -P -- "${TMPDIR:-/tmp}" || exit 1
case $PWD in /*[[:cntrl:]]*) exit 1 ;; /*) ;; *) exit 1 ;; esac
stop_timer() {
    [ -z "$timer" ] || { kill -KILL "$timer" 2>/dev/null; wait "$timer" 2>/dev/null || :; }
    timer=''
}
# shellcheck disable=SC2329  # 由 EXIT 陷阱调用。
cleanup() {
    stop_timer
    if [ -n "$dir" ]; then
        [ ! -p "$fifo" ] || rm -f "$fifo"
        rmdir "$dir" 2>/dev/null || :
    fi
}
timer='' dir='' fifo=''
dir=$(mktemp -d ./winc.XXXXXXXXXX) || exit 1
fifo=$dir/wait
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
mkfifo "$fifo" || exit 1

fifo_abs=${PWD%/}/${fifo#./}
urlencode "$fifo_abs" || exit 1
encoded_fifo=$reply
printf '\033]777;winc-edit;nonce=%s;%s;%s\007' "$nonce" "$encoded_fifo" "$targets" >/dev/tty || exit 1
unset nonce

# 30 秒内若主程序未接通写端，短暂打开写端以解除读端阻塞并按失败退出。
(sleep 30; [ -p "$fifo" ] && : > "$fifo") 2>/dev/null &
timer=$!
exec 3< "$fifo" || exit 1
stop_timer
rm -f "$fifo" 2>/dev/null || :
rmdir "$dir" 2>/dev/null || :
dir=''

IFS= read -r ack <&3 || {
    printf 'winc: timed out waiting for editor\n' >&2
    exit 1
}
if [ "$ack" != "." ]; then
    printf 'winc: failed to open in editor\n' >&2
    exit 1
fi
IFS= read -r status <&3
if [ "$status" = "ok" ]; then exit 0; fi
exit 1

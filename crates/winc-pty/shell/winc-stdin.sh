#!/bin/sh
# shell 独占管道的创建和清理。标准输入只传会话随机数，用户的输入单独从 fd 3 读取。
# 不通过 argv 或环境传递随机数，也不把用户数据交给终端的 OSC 解析器。
unset nonce
IFS= read -r nonce || exit 1
case $nonce in ''|*[!0-9a-f]*) exit 1 ;; esac

# 在临时目录内只使用相对路径清理，发送时才拼上物理目录，兼容相对路径和末尾的 /。
umask 077
case ${TMPDIR-} in *[[:cntrl:]]*) exit 1 ;; esac
CDPATH='' cd -P -- "${TMPDIR:-/tmp}" || exit 1
case $PWD in /*[[:cntrl:]]*) exit 1 ;; /*) ;; *) exit 1 ;; esac
# 管道可能在子进程执行 sleep 前就接通，此时它仍可能沿用父 shell 的 TERM 处理器。
# 只强制结束本脚本启动的计时器，发送进程仍按正常流程退出。
stop_timer() {
    kill -KILL "$timer" 2>/dev/null
}
# shellcheck disable=SC2329  # 由 EXIT 陷阱调用。
cleanup() {
    [ -z "$timer" ] || stop_timer
    [ -z "$sender" ] || kill "$sender" 2>/dev/null
    if [ -n "$dir" ]; then
        [ ! -p "$fifo" ] || rm -f "$fifo"
        rmdir "$dir"
    fi
}
timer='' sender=''
dir=$(mktemp -d ./winc.XXXXXXXXXX) || exit 1
fifo=$dir/stdin
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
mkfifo "$fifo" || exit 1

# 按字节转义目录名，不能让其中的分号、百分号等改变 OSC 消息的字段。
bytes=$(printf '%s' "${PWD%/}/${fifo#./}" | od -An -v -tx1) || exit 1
encoded=
for byte in $bytes; do encoded=$encoded%$byte; done
printf '\033]777;winc-open;nonce=%s;stdin;0;0;%s\007' "$nonce" "$encoded" >/dev/tty || exit 1

# 只有打开管道时等待接收方。写端接通即终止计时器，随后可持续接收前台输入。
# head -c 会缓存管道中的零散输入；由应用统一限量，接收方停止后写端随管道关闭退出。
unset nonce
sleep 30 3<&- &
timer=$!
# shellcheck disable=SC2094  # 只解除 FIFO 的目录项，不读取或改写管道中的数据。
{
    # 接通后双方持有文件描述符即可通信，不必把管道名留到读取完成。
    rm -f "$fifo" || exit 1
    stop_timer || exit 1
    exec cat -u
} <&3 >"$fifo" &
sender=$!
wait "$timer" 2>/dev/null
timer=
if [ -p "$fifo" ]; then
    printf 'winc: timed out waiting for standard input receiver\n' >&2
    exit 1
fi
rmdir "$dir" || exit 1
dir=
wait "$sender"
code=$?
sender=
exit "$code"

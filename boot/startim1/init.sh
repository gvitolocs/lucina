#!/bin/sh
# PID 1 of the starTIM1 Diana image: the vendor Linux 2.6.38 kernel (the same bytes the stock `recovery`
# partition carries) with our root in RAM. No Android is *started* — no init, no zygote, no /data — but
# `/system` does come up read-only (yaffs2) when a boot needs something out of it: the AR6003 modules and
# firmware for Wi-Fi, and `/system/bin/adbd` for the cable. What runs is still BusyBox and the Rust programs of
# this repo, and the way in is SSH over the USB cable (`lucina-sshd`, `services/lucina-remote`).
#
# Written against this kernel's own tables rather than a general Android recipe:
#   - `# CONFIG_DEVTMPFS is not set` (`meta/config`): nothing fills /dev. /dev/console, /dev/null and /dev/kmsg
#     come from the archive — the kernel opens the console before it execs this file — and everything else is
#     mknod'ed here, with majors read out of /proc/devices rather than remembered.
#   - The gadget is the `usb_composite` one (`dumps/Image.raw`: `enable_store` -> `usb_function_set_enabled`,
#     `android_enable_function`, the product table at 0xc075c10c), NOT the usual `android_usb` `functions`
#     string, which this build does not have. /sys/class/android_usb is absent; the vendor's own `init.rc`
#     writes /sys/class/usb_composite/<name>/enable, and that file only accepts the names the driver
#     whitelists — measured on the handset as the directories under /sys/class/usb_composite: rndis,
#     usb_mass_storage, adb, diag, modem, nmea, rmnet.
#   - `loglevel=1` in the built-in command line is silence, and `console=ttyDCC0` reaches nobody we can read,
#     so everything worth knowing goes to the kernel log (which the ram_console hands to the next
#     boot as /proc/last_kmsg) and to a file, which is also offered on a mass-storage LUN.

export PATH=/bin:/sbin:/usr/bin:/usr/sbin
export HOME=/root
export TERM=linux

LOG=/lucina-boot.log
KMSG=/dev/kmsg
[ -c "$KMSG" ] || mknod "$KMSG" c 1 11 2> /dev/null
[ -c "$KMSG" ] && chmod 600 "$KMSG" 2> /dev/null

say() {
    up=$(cut -d ' ' -f 1 /proc/uptime 2> /dev/null)
    line="LUCINA-DIANA ${up:-0.0}: $*"
    echo "$line" >> "$LOG" 2> /dev/null
    [ -c "$KMSG" ] && echo "$line" > "$KMSG" 2> /dev/null
    echo "$line"
}

# The one runtime directory, prepared the way boot/remote/init.sh prepares it: tmpfs on /run, state and logs
# under /run/lucina, created before the first writer in this file. Everything that runs before the data area
# is mounted — the deadline output, the entropy probe, the adb/fbtext/sshd supervisors, the whole Wi-Fi
# block — lands in $RUNDIR, and the $logdir block further down falls back to this same directory when there
# is no /data, so the file has one directory mechanism and not two. The explicit 755 matters: the vendor
# wpa_supplicant drops to uid 1010 and must still be able to enter the directory to re-open its config.
mkdir -p /run
mount -t tmpfs tmpfs /run 2> /dev/null
RUNDIR=/run/lucina
mkdir -p "$RUNDIR"
chmod 755 "$RUNDIR"

# `timeout` is not usable in this image. Measured on the handset: `timeout 5 sleep 1`, `timeout 3 sleep 1`,
# `timeout 1500 sleep 1` and `timeout 5000 sleep 2` all come back 143 within a few milliseconds of being
# started, whatever the number, while `timeout 5 /bin/echo hi` succeeds -- the child is signalled as soon as it
# has not already exited. That is why the seeder's `rc=143` was read for two cycles as the program dying at its
# `before:` line: run without `timeout` it finishes in 2.9 s and reports `random-check: passed`. It is also why
# the `entropy:` line below no longer uses it -- `0 byte(s) in 2 s` was the applet, not the pool.
#
# So the deadline is the shell's own: run the command in the background, watch it with `kill -0`, and kill it
# once the seconds are up. The status is preserved, which is the part that was being believed.
with_deadline() { # seconds, then the command; its output goes to stdout, its status becomes ours
    d=$1
    shift
    spid=$(cut -d ' ' -f 1 /proc/self/stat 2> /dev/null)
    dl_out="$RUNDIR/deadline.${spid:-$$}.out"
    "$@" > "$dl_out" 2>&1 &
    p=$!
    n=0
    while [ "$n" -lt "$d" ] && kill -0 "$p" 2> /dev/null; do
        sleep 1
        n=$((n + 1))
    done
    if kill -0 "$p" 2> /dev/null; then
        kill "$p" 2> /dev/null
        sleep 1
        kill -0 "$p" 2> /dev/null && kill -9 "$p" 2> /dev/null
        wait "$p" 2> /dev/null
        rc=143
    else
        wait "$p" 2> /dev/null
        rc=$?
    fi
    cat "$dl_out" 2> /dev/null
    rm -f "$dl_out" 2> /dev/null
    return "$rc"
}

# The first line is the experiment. A previous cycle could not answer whether /init ran at all: the phone
# answered SCSI for half an hour, but nothing came onto the bus and no log was readable. This line lands in
# last_kmsg, on the LUN and on the console, so the next cycle has an answer whichever of them survives.
say "init: build $(cat /etc/lucina-boot-id 2> /dev/null), kernel $(uname -r)"

mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t tmpfs tmpfs /tmp
chmod 1777 /tmp
# No second `mount -t tmpfs tmpfs /run` here: /run was mounted at the top, and remounting it would bury
# $RUNDIR and every file already written under it.
echo 7 4 1 7 > /proc/sys/kernel/printk
echo lucinaos > /proc/sys/kernel/hostname
# The vendor kernel creates `lo` but leaves it down; nothing in this root brings it up except here, and a down
# loopback means no program on the phone can reach its own ports.
ifconfig lo 127.0.0.1 up 2> /dev/null || ip link set lo up 2> /dev/null
say "net before usb: $(ls /sys/class/net 2> /dev/null | tr '\n' ' '), lo $(grep -c . /proc/net/route 2> /dev/null) route(s)"

# What the kernel believes it was told. This line is what separates "our command line arrived" from "the
# built-in CONFIG_CMDLINE won", which nothing observable from the laptop can distinguish on its own.
say "cmdline: $(cat /proc/cmdline 2> /dev/null)"
say "parts: $(tr -s ' \n' ' ' < /proc/partitions 2> /dev/null)"
# `-i` because ARM spells the line `Processor : ARMv7 Processor rev 2` while x86 spells it `processor : 0`; a
# case-sensitive count on this board returned 0 CPUs, which is the kind of number that gets believed later.
say "mem: $(grep MemTotal /proc/meminfo 2> /dev/null | tr -s ' ' | cut -d ' ' -f 2) KiB, cpu $(grep -ci processor /proc/cpuinfo 2> /dev/null)"

# No `awk` anywhere in this file. The awk applet of the BusyBox this image carries segfaults (SIGSEGV at
# si_addr 0x84) on armv7-musl -- proven under qemu-arm and visible on the handset as the blank `mem:` line --
# so a probe written with it reports absence, not emptiness. Two cycles read "no mtd character device" and
# "no mmc partition" from a kernel that has both. Everything here is grep, cut, tr, sed and the shell's own
# parameter expansion, with majors and minors taken from the `dev` attribute in sysfs.
mknod_() { # path, c|b, major, minor, mode
    [ -e "$1" ] || mknod "$1" "$2" "$3" "$4" 2> /dev/null
    chmod "$5" "$1" 2> /dev/null
}
for n in null:c:1:3:666 zero:c:1:5:666 random:c:1:8:666 urandom:c:1:9:666 tty:c:5:0:666 \
         console:c:5:1:620 ptmx:c:5:2:666 kmsg:c:1:11:600; do
    path=${n%%:*}; r=${n#*:}; kind=${r%%:*}; rest=${r#*:}; maj=${rest%%:*}; rest=${rest#*:}
    mknod_ "/dev/$path" "$kind" "$maj" "${rest%%:*}" "${rest#*:}"
done
mkdir -p /dev/pts /dev/shm
mount -t devpts devpts /dev/pts
chmod 1777 /dev/shm
# `/dev/ptmx` above is a real node (c 5, 2), not the usual `ln -s pts/ptmx /dev/ptmx`, and that is a property of
# this kernel rather than a style choice: devpts only learned to create its own ptmx inode in 3.3 (with the
# `ptmxmode=` option), so on 2.6.38 that link dangles and `openpt()` answers ENOENT. `lucina-sshd` then refuses
# the shell request -- and says `cannot start /bin/sh`, because `process::spawn` returns the pty error and
# conn.rs names the program it was about to run. Observed on the handset: `exec` worked, `ssh -tt` did not, and
# `ls -la /dev/pts` was empty. The mount options are left at their defaults here because an unknown one makes
# devpts fail the whole mount.

# The panel. Its major is allocated at runtime (29 on this build), so it is read from sysfs like the mtd and mmc
# nodes rather than remembered: `# CONFIG_DEVTMPFS is not set` means nothing fills /dev for us. This kernel has
# `# CONFIG_VT is not set` and no frame buffer console at all, so there is no /dev/ttyN and nothing in it can put
# a character on the screen -- `lucina-fbtext`, below, is what draws the boot log into the pixels.
fbdev=$(cat /sys/class/graphics/fb0/dev 2> /dev/null)
if [ -n "$fbdev" ]; then
    mknod_ /dev/fb0 c "${fbdev%%:*}" "${fbdev##*:}" 660
    say "fb: /dev/fb0 $fbdev, $(cat /sys/class/graphics/fb0/virtual_size 2> /dev/null), $(cat /sys/class/graphics/fb0/bits_per_pixel 2> /dev/null) bpp, backlight $(cat /sys/class/leds/lcd-backlight/brightness 2> /dev/null)/$(cat /sys/class/leds/lcd-backlight/max_brightness 2> /dev/null)"
else
    say "fb: no /sys/class/graphics/fb0/dev, screen left alone"
fi

# ---- the input nodes -------------------------------------------------------------------------------------
#
# The kernel registers the digitiser and the keys -- they are in /proc/bus/input/devices and under
# /sys/class/input -- but `# CONFIG_DEVTMPFS is not set` means nothing creates their nodes, so the first app
# that opens /dev/input/event1 gets ENOENT. Majors and minors come from each device's own sysfs `dev`
# attribute, the same way the fb and mtd nodes are made above.
#
# Measured with /sbin/startim1-input on the handset (2026-12-05): event1 is `ms-msg20xx`, the touchscreen, and
# it reports ABS_MT_POSITION_X 0..320 and ABS_MT_POSITION_Y 0..480 -- the panel's own geometry, so no scaling
# is needed -- plus ABS_MT_TRACKING_ID 0..2 (three contacts) and no ABS_MT_SLOT, which is the pre-slot
# multitouch protocol: one contact per SYN_MT_REPORT, all contacts inside one SYN_REPORT. event2 is the
# keypad (`7x27a_kp`) carrying KEY_HOME 102, KEY_MENU 139, KEY_BACK 158, KEY_SEARCH 217; event3 the volume
# keys; event0 the accelerometer (`bma2x2`, ABS_X/Y/Z +-8192) for orientation; event5 proximity, event6 the
# wired headset. `/dev/uinput` is included so a test can synthesise a touch instead of needing a finger.
mkdir -p /dev/input
inev=0
for d in /sys/class/input/event*; do
    [ -r "$d/dev" ] || continue
    v=$(cat "$d/dev" 2> /dev/null)
    [ -n "$v" ] || continue
    n=${d%/dev}
    n=${n##*/}
    mknod_ "/dev/input/$n" c "${v%%:*}" "${v##*:}" 600
    inev=$((inev + 1))
done
uv=$(cat /sys/class/misc/uinput/dev 2> /dev/null)
[ -n "$uv" ] && mknod_ /dev/uinput c "${uv%%:*}" "${uv##*:}" 660
say "input: $inev event node(s), uinput ${uv:-absent}"

# ---- the modem transport nodes (SMD packet QMI + ONCRPC) ---------------------------------------------------
#
# The vendor 2.6.38.6+ kernel builds in `smd_pkt` (class smdpkt: /dev/smdcntl0..7 for QMI CTL/DMS/NAS/UIM) and
# `smd_rpcrouter` (class oncrpc: /dev/oncrpc/<prog>:<vers> for WMS_FUSION SMS, CM_FUSION, MMGSDILIB_FUSION,
# PBMLIB_FUSION, UIM_FUSION). Because CONFIG_DEVTMPFS is unset, /init mknod's them from sysfs for lucina-modem.
smdn=0
for d in /sys/class/smdpkt/*; do
    [ -r "$d/dev" ] || continue
    v=$(cat "$d/dev" 2> /dev/null)
    [ -n "$v" ] || continue
    n=${d##*/}
    mknod_ "/dev/$n" c "${v%%:*}" "${v##*:}" 600
    smdn=$((smdn + 1))
done
mkdir -p /dev/oncrpc
rpcn=0
for d in /sys/class/oncrpc/*; do
    [ -r "$d/dev" ] || continue
    v=$(cat "$d/dev" 2> /dev/null)
    [ -n "$v" ] || continue
    n=${d##*/}
    mknod_ "/dev/oncrpc/$n" c "${v%%:*}" "${v##*:}" 600
    rpcn=$((rpcn + 1))
done
say "modem: $smdn smdpkt node(s), $rpcn oncrpc node(s)"

# ---- the data area: UBIFS on `userdata` --------------------------------------------------------------------
#
# Everything above lives in a ramdisk, so nothing in it survives a reboot: no identity, no state, no apps. The
# partition for that is `userdata` -- mtd12, 183500288 bytes, 128 KiB erase blocks. On 2026-12-05 the whole
# partition was streamed over the cable and examined on the workstation: 183500288 bytes read, 0 of them
# anything other than 0xFF (notes/userdata-partition-20261205.md). No erase block had ever been written, so
# formatting it destroys nothing.
#
# UBIFS rather than yaffs2 because `CONFIG_MTD_UBI=y` and `CONFIG_UBIFS_FS=y` are built into this kernel
# (checked in /proc/config.gz of the running handset) and BusyBox already carries ubiattach and ubimkvol, so no
# module and no new binary is needed -- and because UBIFS enforces permissions. The vfat card under /mnt cannot
# hold a 0600 file, which is exactly why the tailnet node key must not live there.
#
# Gated on a file rather than on a build flag: /init writes to NAND only when the image itself carries
# /etc/lucina/data.conf with `allow_format=yes`. Without that line the whole block is skipped, so no build can
# erase a partition by accident, and the go-ahead is recorded in the image that does it.
if [ -f /etc/lucina/data.conf ] && grep -q '^allow_format=yes' /etc/lucina/data.conf; then
    ubimin=$(sed -n 's/^ *\([0-9]*\) ubi_ctrl$/\1/p' /proc/misc | head -1)
    if [ -z "$ubimin" ]; then
        say "data: no ubi_ctrl in /proc/misc, this kernel has no UBI"
    else
        mknod_ /dev/ubi_ctrl c 10 "$ubimin" 600
        # What separates `mtd12` from its sizes is a colon: the line reads
        # `mtd12: 0af00000 00020000 "userdata"` (byte-dumped on the handset, 2026-12-05 23:40). A pattern that
        # expects a space there matches nothing, and an empty `$mtdn` reads as "no userdata partition" -- which
        # is what left /data unmounted for two whole boots, taking the panel and the tailnet with it because
        # both live in the data area. Same shape as the `system` lookup below.
        mtdn=$(grep -m1 '"userdata"' /proc/mtd 2> /dev/null | sed -n 's/^mtd\([0-9][0-9]*\):.*/\1/p')
        if [ -z "$mtdn" ]; then
            say "data: no userdata partition in /proc/mtd"
        else
            if [ ! -e /sys/class/ubi/ubi0 ]; then
                out=$(with_deadline 120 ubiattach -m "$mtdn" -d 0 /dev/ubi_ctrl)
                say "data: ubiattach -m $mtdn rc=$? ${out:-ok}"
            fi
            uv=$(cat /sys/class/ubi/ubi0/dev 2> /dev/null)
            [ -n "$uv" ] && mknod_ /dev/ubi0 c "${uv%%:*}" "${uv##*:}" 600
            if [ -e /sys/class/ubi/ubi0 ] && [ ! -e /sys/class/ubi/ubi0_0 ]; then
                out=$(with_deadline 60 ubimkvol /dev/ubi0 -N data -m)
                say "data: ubimkvol rc=$? ${out:-ok}"
            fi
            uv=$(cat /sys/class/ubi/ubi0_0/dev 2> /dev/null)
            [ -n "$uv" ] && mknod_ /dev/ubi0_0 c "${uv%%:*}" "${uv##*:}" 600
            mkdir -p /data
            if [ ! -e /dev/ubi0_0 ]; then
                say "data: no ubi0_0 volume node, /data left unmounted"
            elif grep -q ' /data ' /proc/mounts; then
                say "data: /data was already mounted"
            else
                out=$(with_deadline 60 mount -t ubifs ubi0_0 /data)
                if [ $? -ne 0 ]; then
                    out=$(with_deadline 60 mount -t ubifs ubi0:data /data)
                    say "data: mount by name rc=$? ${out:-ok}"
                else
                    say "data: mounted ubi0_0 on /data"
                fi
            fi
            if grep -q ' /data ' /proc/mounts; then
                for d in /data/lucina/state /data/lucina/apps /data/lucina/logs /data/lucina/sim /data/lucina/notifications /data/lucina/secretary; do
                    mkdir -p "$d" && chmod 700 "$d"
                done
                chmod 755 /data/lucina /data/lucina/apps
                # The node key is baked into the image read-only, so the handset has one identity from the first
                # boot; once /data exists the writable copy is authoritative and a reflash cannot orphan it.
                if [ -f /etc/lucina/tailnet.state ] && [ ! -f /data/lucina/state/tsnx.state ]; then
                    cp /etc/lucina/tailnet.state /data/lucina/state/tsnx.state 2> /dev/null &&
                        chmod 600 /data/lucina/state/tsnx.state 2> /dev/null &&
                        say "data: tailnet node key seeded into /data"
                fi
                say "data: $(df -k /data 2> /dev/null | tail -1 | tr -s ' ')"
                # `lucina-shell` and `lucina-accountd` gate /data access on these markers.
                mkdir -p /run/lucina 2> /dev/null
                touch /run/lucina/data-expected /run/lucina/data-ready 2> /dev/null
            fi
        fi
    fi
else
    say "data: no /etc/lucina/data.conf with allow_format=yes, NAND left untouched"
fi

# ---- entropy ------------------------------------------------------------------------------------------
#
# Nothing credits this kernel's pool, so `/dev/random` never becomes readable. From the handset's own image
# (docs/research/startim1-vendor-random-kernel.md): `add_timer_randomness` works the credit out as
# `min(11, 32 - clz(delta >> 1))` where the delta comes from the cycle counter, MSM7627A has none, so the
# value is 0 and `credit_entropy_bits` leaves at its `nbits == 0` test without touching `entropy_count` at all.
# `random_poll` reports POLLIN only at `input_pool.entropy_count >= random_read_wakeup_thresh`, and that
# variable is 64 in this build. So the count stays below 64 for the whole boot.
#
# That matters because `getrandom`'s own Linux fallback -- taken whenever `getrandom(2)` is missing, which is
# every kernel before 3.17 -- opens `/dev/random` and `poll()`s it with a timeout of -1 before it will read
# `/dev/urandom`. Every Rust program that draws a random number therefore waits forever here, and an SSH
# server does it before it has answered anything: the ident goes out, the key exchange is taken in, and the
# cable goes quiet. `RNDADDENTROPY` is the one way in: `random_ioctl` answers it for CAP_SYS_ADMIN by mixing
# the buffer into `input_pool` and crediting the first field of the struct as bits. 128 bits clears 64.
# The gate is `random_read_wakeup_thresh`, the field `random_poll` compares `input_pool.entropy_count` against
# (docs/research/startim1-vendor-random-kernel.md); `write_wakeup_threshold` is a different, lower one.
say "entropy: $(cat /proc/sys/kernel/random/entropy_avail 2> /dev/null) avail, $(cat /proc/sys/kernel/random/read_wakeup_threshold 2> /dev/null) is the read gate"
# Whether `/dev/random` actually answers, which is the thing `random_poll` decides and the getrandom crate waits
# on. Backgrounded and killed by hand rather than through `timeout`, for the reason above: a count of 0 read this
# way means the pool, and a count of 0 read that way meant the applet.
dd if=/dev/random bs=4 count=1 of="$RUNDIR/ent.bin" 2> /dev/null &
ep=$!
sleep 2
if kill -0 "$ep" 2> /dev/null; then
    kill "$ep" 2> /dev/null
    say "entropy: /dev/random did not answer in 2 s"
else
    say "entropy: /dev/random gave $(wc -c < "$RUNDIR/ent.bin" 2> /dev/null) byte(s)"
fi
if [ -x /sbin/lucina-random-check ]; then
    # Run the first seed synchronously (bounded by 15 s; completes in ~2.9 s on hardware) before sshd/tailnet
    # draw randomness, then keep the 30 s background top-up loop running.
    out=$(with_deadline 15 /sbin/lucina-random-check seed)
    rc=$?
    say "seed: $(printf '%s\n' "$out" | tr '\n' ';') rc=$rc"
    (
        n=0
        # Topped up, not fixed once. A read of a secondary pool goes through `xfer_secondary_pool`
        # (0xc028f6a4), whose first instruction after saving its argument is `ldr r0, [r0, #0xc]` -- `r->pull`,
        # returning 0 if there is none -- and whose `bl extract_entropy` is called with that still in `r0`. The
        # secondary pools therefore pull their entropy out of `input_pool`, and `account` (0xc028f428:
        # `subhs r3, r3, r5, lsl #3` then `strhs r3, [r4, #0x28]`) charges it against `input_pool.entropy_count`
        # -- the same field `random_poll` tests against 64. So a gate this clears closes again after a handful of
        # reads. Two rounds every 30 s keeps it open for as long as this kernel runs, for whatever still uses
        # `/dev/random`; this image's own sshd no longer does (third_party/sunset/src/random.rs).
        while :; do
            sleep 30
            with_deadline 20 /sbin/lucina-random-check seed > /dev/null 2>&1
            rc=$?
            n=$((n + 1))
            { [ "$rc" != 0 ] || [ "$n" -le 2 ]; } && say "seed top-up $n rc=$rc"
        done
    ) > /dev/null 2>&1 &
fi

# The MTD table is how anything reaches the flash later, so it is built here whether or not we write.
# /dev/mtdN is char major 90 and /dev/mtdblockN block major 31 (drivers/mtd/{mtdchar,mtdblock}.c); the real
# numbers come from /sys/class/mtd/<name>/dev ("90:13"), which is what the kernel actually allocated.
i=0
mtdnames=""
while read -r dev _size _erase name; do
    case $dev in mtd[0-9]*) ;; *) continue ;; esac  # the `dev:    size   erasesize  name` header
    idx=${dev#mtd}
    idx=${idx%:}
    # Both numbers come from sysfs, and on this kernel that is not a formality. The char minor is *not* the index
    # -- /dev/mtd13 is 90:26 and /dev/mtd10 is 90:20, because drivers/mtd/mtdchar.c allocates minors from an idr
    # rather than using the device number -- and the block side is not in the mtd class at all, it is a
    # /sys/block/mtdblockN device with major 31. A remembered `90:N` would open the wrong partition, and the
    # partition named here is the only one this project writes.
    d=$(cat "/sys/class/mtd/mtd$idx/dev" 2> /dev/null)
    if [ -n "$d" ]; then
        mknod_ "/dev/mtd$idx" c "${d%%:*}" "${d##*:}" 600
    else
        say "mtd$idx$name: no /sys/class/mtd/mtd$idx/dev, node skipped"
    fi
    b=$(cat "/sys/block/mtdblock$idx/dev" 2> /dev/null)
    [ -n "$b" ] && mknod_ "/dev/mtdblock$idx" b "${b%%:*}" "${b##*:}" 600
    mtdnames="$mtdnames $name"
    i=$((i + 1))
done < /proc/mtd
say "mtd: $i devices:$mtdnames"
say "recovery nodes: $(ls -l /dev/mtd13 /dev/mtdblock13 2> /dev/null | tr '\n' ' ')"

# The microSD card is the only storage on this handset that survives the battery coming out, so the log goes
# there too when a card is in.
mmc=""
mmcdev=""
for d in /sys/class/block/mmcblk[0-9]*p[0-9]* /sys/class/block/mmcblk[0-9]*; do
    [ -e "$d" ] || continue
    mmcdev=$(cat "$d/dev" 2> /dev/null)
    if [ -n "$mmcdev" ]; then
        mmc=${d##*/}
        break
    fi
done
if [ -n "$mmc" ]; then
    mknod_ "/dev/$mmc" b "${mmcdev%%:*}" "${mmcdev##*:}" 600
    mkdir -p /mnt
    if mount -o sync,noexec,nosuid,nodev /dev/$mmc /mnt 2> /dev/null; then
        SDLOG=/mnt/lucina-boot.log
        say "sd: $mmc mounted ($mmcdev), log also at $SDLOG"
    else
        say "sd: $mmc ($mmcdev) would not mount"
    fi
else
    say "sd: no mmc partition: $(ls /sys/class/block 2> /dev/null | tr '\n' ' ')"
fi

# ---- the composition -----------------------------------------------------------------------------------
#
# `comp <name> <0|1>` is the vendor's own interface, and the six names are the ones `android_enable_function`
# compares against its whitelist; anything else is -EINVAL. Enabling rndis moves the device to product
# 283b:2054 (rndis alone) or 283b:2055 (rndis+adb) and makes the kernel create usb0; disabling mass storage
# moves it back. Each change is a real disconnect/reconnect on the host, which is why the writes are timed.
C=/sys/class/usb_composite
comp() {
    [ -e "$C/$1/enable" ] || { say "comp $1: no $C/$1/enable"; return 1; }
    # The braces are the fix, not decoration. `err=$(echo x > f 2>&1)` applies `> f` first and then sends
    # stderr to the same file, so the command substitution captures nothing and every write — including one
    # the driver refused with -EINVAL — read as `ok`. Grouping keeps the redirect scoped to the `echo` and
    # brings only the shell's own error text back into `$err`, which is what lines below test. Measured with
    # this image's shell family (bash, dash, busybox ash) against a node whose write fails: the capture holds
    # the error, and a node that accepts the value leaves it empty.
    err=$({ echo "$2" > "$C/$1/enable"; } 2>&1)
    [ -z "$err" ] && say "comp $1 = $2 ok" || say "comp $1 = $2 failed: $err"
    [ -z "$err" ]
}

# The log file, offered on a mass-storage LUN: the two LUNs this kernel comes up with are already bound by
# the host, so `dd if=/dev/sdb` reads this file with no network, no driver and no composition change.
lunfile=""
attach_log() {
    [ -n "$SDLOG" ] && cp "$LOG" "$SDLOG" 2> /dev/null
    for p in ${lunfile:-} /sys/class/usb_mass_storage/lun0/file /sys/class/*/*/lun0/file \
             /sys/class/*/lun0/file /sys/devices/virtual/*/*/lun0/file \
             /sys/devices/virtual/*/*/*/lun0/file /sys/devices/platform/*/*/lun0/file \
             $(find /sys -maxdepth 7 -type d -name lun0 2> /dev/null | sed 's|$|/file|'); do
        [ -e "$p" ] || continue
        # Same shape as `comp` above: the redirect has to stay inside a group, or `$err` is empty by
        # construction and a LUN that refuses the file (an in-use LUN answers -EINVAL) is recorded as the one
        # we attached to.
        err=$({ echo "$LOG" > "$p"; } 2>&1)
        if [ -z "$err" ]; then
            lunfile=$p
            [ -n "$attached" ] || say "log attached to lun0 via $p ($(wc -c < "$LOG") bytes)"
            attached=1
            return 0
        fi
        say "$p refused $LOG: $err"
    done
    say "no writable LUN file attribute: $(ls -d /sys/class/*/*/lun? /sys/class/*/lun? 2> /dev/null | tr '\n' ' ')"
    nolun=1
    return 1
}

say "usb: $(ls /sys/class/usb_composite 2> /dev/null | tr '\n' ' ')"
say "net at boot: $(ls /sys/class/net 2> /dev/null | tr '\n' ' ')"
attach_log

wait_usb0() { # seconds
    n=0
    while [ "$n" -lt "$1" ]; do
        [ -e /sys/class/net/usb0 ] && return 0
        sleep 1
        n=$((n + 1))
    done
    return 1
}

# /system, read-only, by partition name rather than remembered number: the Wi-Fi modules, its firmware and adbd
# live there and none of them is worth a NAND write. The node comes from /proc/devices and /proc/mtd because
# this kernel has no devtmpfs to make it. yaffs2 is the only filesystem the vendor build has for this flash.
#
# Two ways to get this wrong, both found live on the handset on 2026-12-05 rather than by reading. The number
# that matters is the one in the *label* -- "mtd11: 08000000 ... \"system\"" means minor 11 -- not the size in
# the next column, which is 134217728 and gets refused by mknod as out of range. And the major is the one on
# the `mtdblock` line (31); the `mtd` line (90) is the character side, which mount does not accept. The
# combination that works is what scripts/startim1-wifi.sh was measured with: b 31 11.
mount_system() {
    mkdir -p /dev/block /system
    grep -q " /system " /proc/mounts && return 0
    num=$(grep -m1 '"system"' /proc/mtd 2> /dev/null | sed -n 's/^mtd\([0-9][0-9]*\):.*/\1/p')
    major=$(sed -n 's/^ *\([0-9][0-9]*\) mtdblock$/\1/p' /proc/devices | head -1)
    case $num in '' | *[!0-9]*) num= ;; esac
    case $major in '' | *[!0-9]*) major= ;; esac
    if [ -z "$num" ] || [ -z "$major" ]; then
        say "system: no usable mtd number and mtdblock major from [$num/$major], /system not mounted"
        return 1
    fi
    mknod_ "/dev/block/mtdblock$num" b "$major" "$num" 600
    mount -t yaffs2 -o ro,nosuid,nodev "/dev/block/mtdblock$num" /system
}
# Pre-mount /system once synchronously if Wi-Fi or fallback adbd will need it, avoiding a parallel mount race.
if [ -r /etc/lucina/wifi.conf ] || [ ! -x /sbin/adbd ]; then
    mount_system > /dev/null 2>&1 || true
fi

if [ -d "$C" ]; then
    # The product table has no entry for {rndis, usb_mass_storage}, so the first try is the plain enable and
    # only if that does not give an interface is mass storage dropped to leave exactly one function on.
    comp rndis 1
    if ! wait_usb0 12; then
        say "no usb0 with rndis on: trying rndis alone"
        comp usb_mass_storage 0
        wait_usb0 12 || { comp rndis 0; comp rndis 1; }
    fi
    if wait_usb0 10; then
        ifconfig usb0 192.168.42.1 netmask 255.255.255.0 up
        say "usb0 up at 192.168.42.1: ssh root@192.168.42.1"
    else
        # No network: put the mass-storage log channel back, since it is the only way to see this boot.
        comp usb_mass_storage 1
        say "no usb0: net is $(ls /sys/class/net 2> /dev/null | tr '\n' ' '), comp states $(for f in $C/*/enable; do printf '%s=%s ' "${f##*usb_composite/}" "$(cat $f 2> /dev/null)"; done)"
    fi
    attach_log
else
    say "no $C in this kernel"
fi

# ---- adb: the cable channel a host without an RNDIS driver can still use ---------------------------------
#
# macOS ships no RNDIS host driver, so with the cable in a Mac this handset is invisible: measured on `mac-home`
# while Diana was running, the device enumerates (283b:2054, High speed) and no driver claims any interface —
# no /dev/cu, no disk, no network interface, `ping 192.168.42.1` unreachable, and no /dev/tun to bridge onto.
# The same vendor kernel however carries the Android adb gadget driver: `adb_bind_config`, `adb_function_bind`,
# `adb_open`, `adb_read`, `adb_write` and the two misc devices `android_adb` and `android_adb_enable` are in
# dumps/Image.raw, and its product table has 283b:2055 = {rndis, adb} — so enabling adb adds a function without
# dropping usb0. `adb` on macOS and on Linux speaks that protocol from userspace, no kernel module and no signed
# DriverKit extension, which is the only way this phone is reachable over the cable from a Mac.
#
# The daemon is the handset's own. This vendor build has no /system/bin/adbd because Android's init.rc runs
# `service adbd /sbin/adbd` out of the boot ramdisk — static ARM ELF, sha256 15d99b757dbcf66f, and the captured
# dmesg shows it having run here ("`adbd' uses 32-bit capabilities"). scripts/diana-startim1.sh lifts that exact
# binary out of the stock recovery ramdisk into our /sbin, so the channel needs no /system and no Android;
# /system/bin/adbd is the fallback. adbd opens /dev/android_adb and /dev/android_adb_enable, and this kernel has
# no devtmpfs to make them, so they come from /proc/misc. Its /dev/log and /dev/socket/property_service are
# absent under Diana and cost it only its own logging.
#
# Enabling a function re-binds the gadget, and a re-bind is a disconnect: usb0 is destroyed and created again, so
# its address has to be re-applied afterwards and the whole thing is rolled back if the interface does not come
# back. It runs detached and only once usb0 exists, so the proven RNDIS-and-SSH path is never the thing at risk.
# /system is mounted read-only for the binary; nothing here writes to NAND.
(
    i=0
    while [ ! -e /sys/class/net/usb0 ] && [ "$i" -lt 60 ]; do sleep 1; i=$((i + 1)); done
    [ -e /sys/class/net/usb0 ] || { say "adb: no usb0, nothing to add adb to"; exit; }
    adbin=/sbin/adbd
    if [ ! -x "$adbin" ]; then
        # Not in this image: fall back to the vendor partition, read-only, before giving up.
        mount_system
        adbin=/system/bin/adbd
    fi
    [ -x "$adbin" ] || { say "adb: no /sbin/adbd and no /system/bin/adbd, staying on rndis alone"; exit; }
    say "adb: enabling the adb function, 283b:2054 -> 283b:2055 (the host sees a disconnect)"
    comp adb 1 || exit
    i=0
    while [ ! -e /sys/class/net/usb0 ] && [ "$i" -lt 30 ]; do sleep 1; i=$((i + 1)); done
    if [ ! -e /sys/class/net/usb0 ]; then
        say "adb: usb0 did not survive the re-bind, rolling adb off again"
        comp adb 0
        comp rndis 0
        comp rndis 1
        wait_usb0 15 && ifconfig usb0 192.168.42.1 netmask 255.255.255.0 up
        exit
    fi
    ifconfig usb0 192.168.42.1 netmask 255.255.255.0 up
    say "adb: usb0 re-addressed at 192.168.42.1 after the re-bind"
    adbmin=$(sed -n 's/^ *\([0-9][0-9]*\) android_adb$/\1/p' /proc/misc | head -1)
    enamin=$(sed -n 's/^ *\([0-9][0-9]*\) android_adb_enable$/\1/p' /proc/misc | head -1)
    if [ -z "$adbmin" ]; then
        say "adb: no android_adb in /proc/misc, adbd would have nothing to open"
        exit
    fi
    mknod_ /dev/android_adb c 10 "$adbmin" 660
    [ -n "$enamin" ] && mknod_ /dev/android_adb_enable c 10 "$enamin" 660
    # Both nodes go to uid 2000. adbd setuids to `shell` (2000) before it opens them, so a root-owned 0660
    # node is unreadable to the process that needs it: measured live on 2026-12-05, where adbd stayed running
    # with zero fds on the gadget and `adb devices` stayed empty; after `chown 2000` the same binary held both
    # nodes and the host listed the handset on the first try. This is ueventd's arrangement on the stock
    # system, and it is the only reason the stock system could adb at all.
    chown 2000 /dev/android_adb /dev/android_adb_enable 2> /dev/null
    # Only one adbd can hold the gadget: a second starts, cannot get the node and sits there with no fd at all
    # (measured -- three instances running, only the first holding both nodes). The loop below therefore never
    # starts a replacement while the previous pid is alive, which is what keeps this to a single instance.
    # This adbd is 2.3-era bionic: no authentication to provision, and a missing /dev/log or
    # /dev/socket/property_service costs it only its own logging. Restarted, but capped, so a binary that cannot
    # work here does not fill the boot log with a loop.
    # Started in the background and then checked, because the exit code of a working adbd says nothing: if
    # the gadget accepts it, adbd stays up for the life of the boot and a foreground call here would never
    # return. The check that matters is whether it opened /dev/android_adb -- that fd is the USB link.
    tries=0
    while [ "$tries" -lt 5 ]; do
        "$adbin" &
        adbd_pid=$!
        sleep 5
        if kill -0 "$adbd_pid" 2> /dev/null; then
            adbfds=$(ls -l /proc/$adbd_pid/fd 2> /dev/null | grep -c android_adb 2> /dev/null)
            case $adbfds in '' | *[!0-9]*) adbfds=0 ;; esac
            say "adb: adbd pid $adbd_pid is up, holding $adbfds fd(s) on the gadget device, $tries restart(s) got it there"
            wait "$adbd_pid"
            say "adb: adbd pid $adbd_pid exited rc $?"
        else
            say "adb: adbd pid $adbd_pid exited rc $? within 5s (attempt $((tries + 1)))"
        fi
        tries=$((tries + 1))
        sleep 3
    done
    say "adb: giving up on adbd; usb0, sshd and the Wi-Fi are unaffected"
) > "$RUNDIR/adb.log" 2>&1 &

# The log, pushed to the laptop as it is written. This is the channel that has to work whatever else does: it
# needs no SSH, no entropy and no driver name to guess, so a boot that fails for a reason nobody thought of is
# still readable. One round of datagrams every five seconds while the rndis interface is there.
(while :; do
    if [ -e /sys/class/net/usb0 ]; then
        { echo "LUCINA-DIANA-LOG $(cut -d ' ' -f 1 /proc/uptime)"; tail -n 50 "$LOG" 2> /dev/null;
          dmesg 2> /dev/null | tail -n 25; } | nc -u -w 1 192.168.42.99 5514 2> /dev/null
    fi
    sleep 5
done) > /dev/null 2>&1 &
(while :; do
    sleep 20
    [ -n "$nolun" ] || attach_log > /dev/null 2>&1
    [ -n "$SDLOG" ] && cp "$LOG" "$SDLOG" 2> /dev/null
done) > /dev/null 2>&1 &

# ---- the panel, and what it takes to keep it lit -------------------------------------------------------
#
# Two facts about this vendor `msm_fb`, both measured on the handset (docs/research/startim1-bring-up.md 15):
#   - it runs `mipi_hx8357_lcd_off` when the *last* opener of /dev/fb0 closes it. The pixels stay in memory and
#     still read back byte-exact, and the glass is dark: a writer that opens, paints and exits is a writer that
#     blanks the screen. `blank` reads empty and `state` reads 0 either way, so nothing in sysfs reports it.
#   - the backlight re-arms on a *change* only. With `brightness` already 255, writing 255 again does nothing,
#     and the panel stays dark after a power cycle; 0 then 255 is what lit the glass.
# So one process holds the device open for the rest of the boot, the backlight is re-asserted the long way
# round, and the splash -- if the image carries one -- is painted before the log writer takes the pixels over.
if [ -c /dev/fb0 ]; then
    (while :; do sleep 3600; done) > /dev/fb0 2> /dev/null &
    echo 0 > /sys/class/leds/lcd-backlight/brightness 2> /dev/null
    sleep 1
    echo 255 > /sys/class/leds/lcd-backlight/brightness 2> /dev/null
    if [ -f /lucina-splash.565 ] &&
        dd if=/lucina-splash.565 of=/dev/fb0 bs=307200 count=3 > /dev/null 2>&1; then
        # 320x480 RGB565 little-endian, three pages of 307200 B (`stride` 640, `virtual_size` 320,1440). The
        # log writer below repaints these pixels as soon as it starts; the splash is what the boot shows first.
        say "screen: /dev/fb0 held open, backlight re-asserted, splash painted"
    else
        say "screen: /dev/fb0 held open, backlight re-asserted, no splash in the image"
    fi
fi

# The boot log on the LCD, as it is written. This is the only channel that needs no cable, no driver name, no
# network and no Android, so it is what a boot that failed for a reason nobody thought of is read by -- the owner
# sees commands on the screen instead of a black panel. `lucina-fbtext` exits at EOF and leaves the last frame on
# the glass, so a supervisor that restarts it on the same file keeps the screen and picks up the new lines; the
# reason for an exit goes to /run/lucina/fbtext.log, which is in the log the screen itself is showing. Nothing is
# `say`ed from inside the loop: a crash that repeats would feed itself.
if [ -x /sbin/lucina-fbtext ] && [ -c /dev/fb0 ] &&
    [ ! -x /data/lucina/apps/lucina-app-glass ] && [ ! -x /data/lucina/apps/lucina-shell ]; then
    say "screen: /sbin/lucina-fbtext started on /dev/fb0"
    (while :; do
        tail -n +1 -f "$LOG" 2> /dev/null | /sbin/lucina-fbtext /dev/fb0
        sleep 2
    done) > "$RUNDIR/fbtext.log" 2>&1 &
elif [ -x /data/lucina/apps/lucina-app-glass ] || [ -x /data/lucina/apps/lucina-shell ]; then
    # Diana paints the panel herself; a second writer on the same pixels is a flicker, not a UI. The boot log
    # still goes to the file, the LUN and kmsg, and the keeper above holds /dev/fb0 open so the driver does not
    # power the glass down between the splash and the UI.
    say "screen: Diana's own UI is installed in /data, the log writer stands down for it"
fi

# sshd waits for its own interface instead of failing every second against a socket that is not there yet,
# which would bury the boot log it is supposed to be reachable through. What it prints goes into that log as
# well: /run is gone as soon as the phone is not running this kernel, and an exit reason nobody sees is the
# same as an exit that never happened.
# Bind sshd on loopback (for lucina-tailnet bridge) and separately on usb0 (192.168.42.1:22) instead of
# 0.0.0.0:22 so root SSH is never exposed on untrusted wlan0 LANs.
(while :; do
    /sbin/lucina-sshd --listen 127.0.0.1:22 -v 2>&1
    say "sshd(lo) exited, restarting: $(tail -3 "$RUNDIR/sshd-lo.log" 2> /dev/null | tr '\n' ';')"
    sleep 2
done) > "$RUNDIR/sshd-lo.log" 2>&1 &
(while :; do
    while [ ! -e /sys/class/net/usb0 ]; do sleep 5; done
    /sbin/lucina-sshd --listen 192.168.42.1:22 -v 2>&1
    say "sshd(usb0) exited, restarting: $(tail -3 "$RUNDIR/sshd.log" 2> /dev/null | tr '\n' ';')"
    sleep 2
done) > "$RUNDIR/sshd.log" 2>&1 &

# ---- Wi-Fi, when the image was given a network to join ---------------------------------------------------
#
# The radio is an AR6003 on mmc1 and it is not in this kernel: the vendor ships it as two modules, and the card
# does not enumerate at all until `ar6000.ko` asks for it -- the SDIO scan is a side effect of that `insmod`
# (docs/research/startim1-bring-up.md 16). So this mounts /system read-only -- the only Android partition Diana
# touches, for the modules, the firmware, and the bionic `wpa_supplicant` and `iwconfig`, which run under this
# root as-is -- and writes a supplicant config that avoids what kills that build: `-B` and `-f` segfault, and a
# `ctrl_interface` line either segfaults at parse (without `GROUP=`) or dies in `chown` after the process has
# setuid'd to uid 1010 (with it). The price of dropping it is no `wpa_cli`.
#
# Nothing here writes to NAND: /system comes up `-o ro` and /data is never mounted. Without
# /etc/lucina/wifi.conf this whole block is skipped, so an image built without a credential boots exactly as it
# did before. The passphrase is never `say`ed; the log records the association, not the secret. `ip=dhcp` takes a
# lease with this BusyBox's own `udhcpc` (the vendor `dhcpcd` 4.0.15 is unusable: it exits without a lease); any
# other `ip=` is set statically. Note the MAC is randomised at every boot (`/data/misc/wifi/softmac` is
# unreadable, and `SIOCSIFHWADDR` is refused), so neither address is a stable identity across boots.
if [ -f /etc/lucina/wifi.conf ]; then
    (
        ssid=$(sed -n 's/^ssid=//p' /etc/lucina/wifi.conf | head -1)
        psk=$(sed -n 's/^psk=//p' /etc/lucina/wifi.conf | head -1)
        wip=$(sed -n 's/^ip=//p' /etc/lucina/wifi.conf | head -1)
        wnet=$(sed -n 's/^net=//p' /etc/lucina/wifi.conf | head -1)
        wgw=$(sed -n 's/^gw=//p' /etc/lucina/wifi.conf | head -1)
        if [ -z "$ssid" ] || [ -z "$psk" ]; then
            say "wifi: /etc/lucina/wifi.conf has no ssid= or psk=, WLAN left down"
            exit
        fi
        if ! mount_system || [ ! -e /system/wifi/ar6000.ko ]; then
            say "wifi: /system did not mount, WLAN left down"
            exit
        fi
        # `/system/bin/insmod` and not the applet: the vendor's toolbox copy is the one measured loading these
        # two modules on this kernel (scripts/startim1-wifi.sh, docs/research/startim1-bring-up.md 16), and
        # /system is mounted by this point either way. Found live on 2026-12-05 -- with the BusyBox applet the
        # WLAN never came up on a boot whose /bin did not link it.
        grep -q '^librasdioif ' /proc/modules || /system/bin/insmod /system/lib/modules/librasdioif.ko
        grep -q '^ar6000 ' /proc/modules ||
            /system/bin/insmod /system/wifi/ar6000.ko ifname=wlan0 fwpath=/system/wifi/ath6k/
        i=0
        while [ ! -e /sys/class/net/wlan0 ] && [ "$i" -lt 20 ]; do
            sleep 1
            i=$((i + 1))
        done
        if [ ! -e /sys/class/net/wlan0 ]; then
            say "wifi: ar6000 loaded but no wlan0 appeared"
            exit
        fi
        # Already on a network? Stop here, before anything is written. This is not a nicety: a live test of this
        # block ran against an interface that was already associated, and the WLAN went down during it -- a second
        # supplicant, or a re-address of a link someone is sitting on, is enough to deauth. When it works, leave
        # it alone; that is also what makes a re-run cheap.
        ifconfig wlan0 up
        if /system/bin/iwconfig wlan0 2> /dev/null | grep -q 'ESSID:"[^"]'; then
            say "wifi: wlan0 already associated, leaving it alone"
            exit
        fi
        umask 077
        # The passphrase lives in volatile RAM on purpose, not in persistent /data: like the whole Wi-Fi path
        # (docs/08) it must die with the battery so no NAND dump ever carries it, and this is the same directory
        # scripts/startim1-wifi.sh writes on a re-run, so config and supplicant log always come as one pair.
        printf 'network={\n  ssid="%s"\n  psk="%s"\n  key_mgmt=WPA-PSK\n}\n' "$ssid" "$psk" > "$RUNDIR/wpa.conf"
        unset psk
        # Owned by uid 1010, not just readable by root. This vendor supplicant drops to the `wifi` uid before
        # it opens the config a second time, and a root-owned 0600 file then makes it segfault with no output at
        # all -- measured live on 2026-12-05: mode 600 root:root gives rc 139, mode 600 1010:root and 644 both
        # leave it running and it associates within 20 s. Keeping 0600 means the passphrase stays unreadable to
        # anything that is not root or the supplicant.
        chown 1010 "$RUNDIR/wpa.conf" 2> /dev/null
        # no `-B`: it segfaults. Detach instead, so a crash is not also a lost process group. And never a second
        # copy: this block is safe to re-run on a live boot, which is how it gets tested without a reboot.
        if ! ps 2> /dev/null | grep -q '[w]pa_supplicant'; then
            setsid /system/bin/wpa_supplicant -i wlan0 -c "$RUNDIR/wpa.conf" -D wext -dd > "$RUNDIR/wpa.log" 2>&1 &
        fi
        i=0
        while [ "$i" -lt 40 ]; do
            /system/bin/iwconfig wlan0 2> /dev/null | grep -q 'Access Point: *[0-9A-Fa-f][0-9A-Fa-f]:' && break
            i=$((i + 1))
            sleep 1
        done
        ap=$(/system/bin/iwconfig wlan0 2> /dev/null | sed -n 's/.*Access Point: \([^ ]*\).*/\1/p')
        ifconfig wlan0 up
        if [ "$wip" = dhcp ]; then
            # The vendor `dhcpcd` is broken (it exits without a lease), but this BusyBox has `udhcpc` and no lease
            # script, so the script is written here. `-n -q` takes one lease and leaves, which is what a boot wants.
            cat > "$RUNDIR/udhcpc.script" <<'LEASE'
#!/bin/sh
[ "$1" = bound ] || [ "$1" = renew ] || exit 0
ifconfig "$interface" 0.0.0.0
ifconfig "$interface" "$ip" netmask "${subnet:-255.255.255.0}" up
if [ -n "$router" ]; then
    route del default 2> /dev/null
    route add default gw "$router" "$interface"
fi
LEASE
            chmod 700 "$RUNDIR/udhcpc.script"
            if udhcpc -i wlan0 -s "$RUNDIR/udhcpc.script" -n -q > "$RUNDIR/udhcpc.log" 2>&1; then
                wip=$(ifconfig wlan0 | sed -n 's/.*inet addr:\([0-9.]*\).*/\1/p')
            else
                say "wifi: udhcpc took no lease ($RUNDIR/udhcpc.log), WLAN may be unaddressed"
                wip=
            fi
        elif [ -n "$wip" ]; then
            ifconfig wlan0 "$wip" netmask "${wnet:-255.255.255.0}" up
            [ -n "$wgw" ] && route add default gw "$wgw" wlan0 2> /dev/null
        fi
        # power save costs ~50x the round trip on this driver: 132 ms average with it on, 2.3 ms with it off
        /system/bin/iwconfig wlan0 power off > /dev/null 2>&1
        case $ap in
            "" | 00:00:00:00:00:00) say "wifi: no association to $ssid after 40 s (see $RUNDIR/wpa.log)" ;;
            *) say "wifi: associated to $ssid via $ap, wlan0 ${wip:-no address} -- ssh root@${wip:-192.168.42.1}" ;;
        esac
    ) > "$RUNDIR/wifi.log" 2>&1 &
fi

# ---- the tailnet, when the image was given one ----------------------------------------------------------
#
# Diana is reachable from anywhere on the owner's tailnet, not only from the cable or the LAN. The engine is
# `lucina-tailnet` (crates/lucina-tailnet over the vendored tailscale-nx sans-IO core): WireGuard, DERP and
# Noise-over-HTTP/2 in Rust, with a userspace TCP/IP stack, so it needs two sockets and a wall clock and never
# asks this 2.6.38 kernel for a TUN device it does not have. Measured on the live handset 2026-12-05: the same
# binary registers with controlplane.tailscale.com and reports an endpoint, with nothing from Android running.
#
# Two prerequisites are not met by anything earlier in this boot, and both were measured as failures before
# they were fixed here:
#   * no clock. This kernel has no RTC driver and the handset exposes no /dev/rtc, so the wall clock starts at
#     2012-01-02 every boot and rustls rejects the control plane's certificate. BusyBox `rdate` here is the
#     RFC-868 build (`-u` is not an option) and `ntpd -dn` was left sitting for 100 s without stepping, so the
#     clock comes from `lucina-timesync` instead: SNTP to the default gateway first, which on the owner's
#     network is the FRITZ!Box and needs no name lookup (measured: "clock set from 192.168.1.1:123").
#   * no resolver. There is no /etc/resolv.conf in this root and musl does not invent one, so every name lookup
#     fails until it is written. The gateway is the resolver the handset already uses.
#
# Nothing here writes an mtd partition — no `nandwrite`, no raw NAND; every file below is an ordinary write into
# the mounted data area or the ramdisk. The node key lives in the state file (`0600` under /run on the ramdisk,
# or on the SD card when that is what the config asks for: vfat cannot carry the mode, so a state file there is
# readable by anything that can read the card). With no config file the block is skipped, and the image boots as
# it did before.
# The engine normally lives in the data area: it is 4.1 MB and the boot partition's payload budget is barely
# bigger than the kernel, so a ramdisk that carried it would leave no room for anything else. /sbin is the
# fallback for a build that has no /data.
tnbin=/sbin/lucina-tailnet
[ -x /data/lucina/apps/lucina-tailnet ] && tnbin=/data/lucina/apps/lucina-tailnet
tsbin=/sbin/lucina-timesync
[ -x /data/lucina/apps/lucina-timesync ] && tsbin=/data/lucina/apps/lucina-timesync

# Where this block's own files go, as one mechanism with $RUNDIR at the top of the file: everything that runs
# after the data area is mounted belongs on flash -- the owner's rule (2026-12-06) is that a log does not live
# in RAM -- so $logdir moves to /data/lucina/logs and joins panel.log, shell.log and shell.out there. Every-
# thing that runs before the mount, and everything on a build with no data area at all, stays under $RUNDIR on
# the tmpfs, which is the same place and the same directory variable: no second, competing scheme. The mkdir
# is not redundant: the loop at the data block makes /data/lucina/logs only on the boot where init itself
# mounts /data, and the `data: /data was already mounted` path skips it.
if grep -q ' /data ' /proc/mounts 2> /dev/null && mkdir -p /data/lucina/logs 2> /dev/null; then
    logdir=/data/lucina/logs
else
    logdir=$RUNDIR
    say "logs: no data area to hold files, tailnet and timesync output goes to $logdir on the tmpfs"
fi

if [ -x "$tnbin" ] && [ -f /etc/lucina/tailnet.conf ]; then
    (
        i=0
        gw=
        while [ "$i" -lt 90 ]; do
            # `route -n`, not /proc/net/route: that file starts each line with the interface and prints the
            # gateway in hex, so a match on a dotted default line never fires. Measured live 2026-12-05: with
            # the /proc/net/route form this block waited out its 90 s and reported "no default route" on a
            # handset that had been routed for a minute.
            gw=$(route -n 2> /dev/null | sed -n 's/^0\.0\.0\.0[ \t]*\([0-9.]*\).*/\1/p' | head -1)
            [ -n "$gw" ] && [ "$gw" != "0.0.0.0" ] && break
            i=$((i + 1))
            sleep 1
        done
        if [ -z "$gw" ] || [ "$gw" = "0.0.0.0" ]; then
            say "tailnet: no default route after 90 s, not started"
            exit
        fi
        [ -s /etc/resolv.conf ] || printf 'nameserver %s\n' "$gw" > /etc/resolv.conf
        if [ -x "$tsbin" ]; then
            with_deadline 40 "$tsbin" --once > "$logdir/timesync.out" 2>&1
            say "timesync: $(tail -1 "$logdir/timesync.out" 2> /dev/null) -- clock now $(busybox date -u +%Y-%m-%dT%H:%M:%SZ)"
            ps 2> /dev/null | grep -q '[l]ucina-timesync' ||
                setsid "$tsbin" > /dev/null 2>&1 < /dev/null &
        fi
        tnhost=$(sed -n 's/^hostname=//p' /etc/lucina/tailnet.conf | head -1)
        tnstate=$(sed -n 's/^state=//p' /etc/lucina/tailnet.conf | head -1)
        tnbridge=$(sed -n 's/^bridge=//p' /etc/lucina/tailnet.conf | head -1)
        tndns=$(sed -n 's/^nameserver=//p' /etc/lucina/tailnet.conf | head -1)
        tnauth=$(sed -n 's/^authkey_file=//p' /etc/lucina/tailnet.conf | head -1)
        [ -n "$tnhost" ] || tnhost=lucina-startim1
        [ -n "$tnstate" ] || tnstate=/run/lucina/tsnx.state
        # With a data area the node key belongs there, so the identity survives independently of the ramdisk; a
        # key that only exists under /run from an earlier boot is moved, not abandoned.
        if grep -q ' /data ' /proc/mounts 2> /dev/null; then
            want=/data/lucina/state/tsnx.state
            mkdir -p "${want%/*}" 2> /dev/null
            if [ ! -s "$want" ] && [ -s "$tnstate" ]; then
                cp "$tnstate" "$want" 2> /dev/null && chmod 600 "$want" 2> /dev/null
            fi
            [ -s "$want" ] && tnstate=$want
        fi
        [ -n "$tnbridge" ] || tnbridge=22=127.0.0.1:22
        [ -n "$tndns" ] && printf 'nameserver %s\n' "$tndns" > /etc/resolv.conf
        mkdir -p "${tnstate%/*}" 2> /dev/null
        # One engine, not two: a second registration replaces the first node's key and the old tunnel dies with
        # it, which reads as the tailnet being flaky.
        if ps 2> /dev/null | grep -q '[l]ucina-tailnet'; then
            say "tailnet: already running, leaving it alone"
            exit
        fi
        set -- up --hostname "$tnhost" --state "$tnstate" --status /run/lucina/tailnet.json \
            --hosts /run/lucina/tailnet-hosts --bridge "$tnbridge"
        [ -n "$tnauth" ] && [ -f "$tnauth" ] && set -- "$@" --authkey-file "$tnauth"
        setsid "$tnbin" "$@" > "$logdir/tailnet.log" 2>&1 < /dev/null &
        i=0
        url=
        while [ "$i" -lt 40 ]; do
            sleep 1
            i=$((i + 1))
            url=$(sed -n 's/.*"login_url":"\([^"]*\)".*/\1/p' /run/lucina/tailnet.json 2> /dev/null | head -1)
            [ -n "$url" ] && break
            grep -q '"state":"running"' /run/lucina/tailnet.json 2> /dev/null && break
        done
        case $url in
            # The URL is single-use and device-bound, and this log is the only place an owner of a headless
            # handset can read it from. It names no secret beyond its own existence.
            "") say "tailnet: $tnhost registered, no login needed (see $logdir/tailnet.log)" ;;
            *) say "tailnet: $tnhost needs a login: $url" ;;
        esac
    ) > "$logdir/tailnet-boot.log" 2>&1 &
fi

# ---- Cellular modem bring-up (QMI + ONCRPC CM_FUSION) ---------------------------------------------------
if [ -x /data/lucina/apps/lucina-modem ] && [ -c /dev/smdcntl0 ]; then
    mkdir -p /data/lucina/logs 2> /dev/null
    (
        /data/lucina/apps/lucina-modem register 1 >> /data/lucina/logs/modem.log 2>&1 < /dev/null
    ) > /dev/null 2>&1 &
    say "modem: lucina-modem register 1 started in background"
fi

# ---- Lucina Secretary account & device bridge (lucina-accountd + lucina-devd) ---------------------------
if [ -x /data/lucina/apps/lucina-accountd ] && grep -q ' /data ' /proc/mounts 2> /dev/null; then
    mkdir -p /run/lucina /data/lucina/logs /data/lucina/secretary 2> /dev/null
    (
        while :; do
            ps 2> /dev/null | grep -q '[l]ucina-accountd' ||
                /data/lucina/apps/lucina-accountd --keep-on-disk \
                    >> /data/lucina/logs/accountd.log 2>&1 < /dev/null
            sleep 5
        done
    ) > /dev/null 2>&1 &
    say "account: lucina-accountd --keep-on-disk started (socket /run/lucina/account.sock)"
fi
if [ -x /data/lucina/apps/lucina-devd ] && grep -q ' /data ' /proc/mounts 2> /dev/null; then
    mkdir -p /run/lucina /data/lucina/logs 2> /dev/null
    (
        sleep 4
        while :; do
            ps 2> /dev/null | grep -q '[l]ucina-devd' ||
                /data/lucina/apps/lucina-devd >> /data/lucina/logs/devd.log 2>&1 < /dev/null
            sleep 8
        done
    ) > /dev/null 2>&1 &
    say "devd: lucina-devd started (Secretary device bridge)"
fi

# ---- Diana on the glass --------------------------------------------------------------------------------
#
# The UI is Diana's own phone concept (`docs/design/phone-concept.md`), not the Juno desktop: `lucina-app-glass
# --panel` (apps/lucina-app-glass/src/panel.rs) takes the same stage the gallery shows inside a Juno window --
# Build, Agenda, Notification and the move between them -- and paints it on /dev/fb0 from the digitiser's own
# touches, at two thirds of a pixel per dp so the 320x480 glass gets a 480x720 dp page and all three screens fit.
# Measured on the live handset 2026-12-05: `panel: msmfb30_80301 320x480 at 16 bpp -> canvas 320x480 px =
# 480x720 dp at 0.667 px/dp`, the first frame 1455 ms after open (the backdrop is generated once), 300 frames in
# 37.0 s -- 8.1 fps, which is what the glass can draw rather than what the loop asks for. The agenda and the
# notification screens rendered by the handset's own binary are byte-for-byte the host's renders (sha256
# dfeb222e25bd and b694eec9bea2), so what was reviewed on the laptop is what the panel shows.
#
# It lives in the data area, not the ramdisk: the binary is 2,989,760 bytes and the payload budget of `boot` is
# 5,505,024, of which the kernel alone takes 3,535,780. Its diagnostics go to /data/lucina/logs/panel.log, not to
# the RAM console: a frame rate and a geometry worth reading after the fact belong on the flash.
#
# Touch is the panel's own: ms-msg20xx speaks the slot-less protocol (ABS_MT_POSITION_X 0..320, ABS_MT_POSITION_Y
# 0..480, one contact per SYN_MT_REPORT, no ABS_X/Y and no BTN_TOUCH), which lucina-app/src/input.rs turns into
# the pointer-and-button stream the stage already handles; a horizontal travel over 48 dp pages the screen, and
# the keypad's MENU 139, BACK 158, SEARCH 217 and HOME 102 page and return.
#
# `lucina-shell` (apps/lucina-shell) stays as the fallback for an image that carries the desktop shell but not
# the phone: whichever is installed is what runs, and the phone wins when both are there.
if [ -x /data/lucina/apps/lucina-app-glass ] && grep -q ' /data ' /proc/mounts 2> /dev/null; then
    mkdir -p /run/lucina /usr/share/fonts /data/lucina/logs 2> /dev/null
    ln -sfn /data/lucina/fonts /usr/share/fonts/dejavu 2> /dev/null
    (
        tries=0
        while [ "$tries" -lt 3 ]; do
            tries=$((tries + 1))
            LUCINA_FONT_DIR=/data/lucina/fonts /data/lucina/apps/lucina-app-glass --panel /dev/fb0 \
                >> /data/lucina/logs/panel.log 2>&1 < /dev/null
            sleep 3
        done
    ) > /dev/null 2>&1 &
    say "screen: lucina-app-glass --panel on /dev/fb0, three supervised tries, log in /data"
elif [ -x /data/lucina/apps/lucina-shell ] && grep -q ' /data ' /proc/mounts 2> /dev/null; then
    mkdir -p /run/lucina /usr/share/fonts /data/lucina/logs 2> /dev/null
    ln -sfn /data/lucina/fonts /usr/share/fonts/dejavu 2> /dev/null
    (
        tries=0
        while [ "$tries" -lt 3 ]; do
            tries=$((tries + 1))
            LUCINA_FONT_DIR=/data/lucina/fonts /data/lucina/apps/lucina-shell --fb /dev/fb0 \
                --log /data/lucina/logs/shell.log >> /data/lucina/logs/shell.out 2>&1 < /dev/null
            sleep 3
        done
    ) > /dev/null 2>&1 &
    say "shell: lucina-shell on /dev/fb0, three supervised tries, apps from /data/lucina/apps"
fi

# A self-test that *reports* rather than one that acts. Every failed boot is already readable without touching
# the phone: the log goes to the mass-storage LUN, to /dev/kmsg for the ram console, and (once usb0 is up) to
# whoever is watching the cable, so a dead sshd is not a silent dead sshd.
#
# There is deliberately no reboot in here. It used to say "five failures and warm-reset into Android, so adb
# comes back and /proc/last_kmsg holds this boot" -- written when Android still owned `boot`. It owns it no
# longer, so that path is a boot loop against our own image: fail, reboot, fail again, forever, with the
# handset unbootable by the time anyone notices and the panel showing nothing. Standing down when a session is
# open is the only decision this loop makes.
(
    fails=0
    while :; do
        sleep 30
        [ -e /sys/class/net/usb0 ] || continue
        # Someone is already in: stand down whatever else the self-test says. Port 22 (0016) in state 01 is an
        # open session; no interval expressions here, because this grep runs in the same BusyBox as the awk that
        # does not.
        if grep -E ':0016 [0-9A-F]+:[0-9A-F]+ 01 ' /proc/net/tcp > /dev/null 2>&1; then
            say "watchdog: an ssh session is open, standing down"
            break
        fi
        ident=$(printf '\n' | nc -w 4 127.0.0.1 22 2> /dev/null | head -1)
        case $ident in
            SSH-*) say "selftest: sshd answers ($ident)"; break ;;
            *) fails=$((fails + 1)); say "selftest: no identification from sshd ($fails in a row)" ;;
        esac
        if [ "$fails" -ge 5 ]; then
            say "watchdog: sshd never answered this boot. The log is on the mass-storage LUN and in the ram"
            say "console; nothing is rebooted, because this partition is Diana now and rebooting changes nothing"
            break
        fi
    done
) > /dev/null 2>&1 &

# A shell on the console as well, for whoever has the debug uart or the ram console.
(while :; do
    setsid /bin/sh -l < /dev/console > /dev/console 2>&1
    sleep 1
done) &

say "Diana on the starTIM1: ssh root@192.168.42.1 over usb0"
attach_log
while :; do
    sleep 60
done

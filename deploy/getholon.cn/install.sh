#!/bin/sh
# getholon.cn's stable CLI entry point. The versioned installer is unmodified.
set -eu

mirror=https://dl.getholon.cn
download_base=$mirror/releases/download

fail() {
    printf 'Holon 镜像安装：%s\n' "$*" >&2
    exit 1
}

command -v curl >/dev/null 2>&1 || fail '需要 curl。'
perl -MJSON::PP -e 1 2>/dev/null || fail '需要 Perl 和 JSON::PP 模块。'
if command -v sha256sum >/dev/null 2>&1; then
    hash() { sha256sum < "$1"; }
elif command -v shasum >/dev/null 2>&1; then
    hash() { shasum -a 256 < "$1"; }
else
    fail '需要 sha256sum 或 shasum。'
fi

dir=$(mktemp -d) || fail '无法创建临时目录。'
trap 'rm -rf "$dir"' 0
trap 'exit 1' HUP INT TERM

fetch() {
    if ! status=$(curl -q -fsS --connect-timeout 10 --max-time 60 \
        -o "$dir/$1" -w '%{http_code}' "$2") || [ "$status" != 200 ]; then
        fail "无法读取 $1（HTTP ${status:-未知}；不跟随重定向）。"
    fi
}

verify() {
    actual=$(hash "$dir/$1") || fail "无法计算 $1 的 SHA-256。"
    [ "${actual%% *}" = "$2" ] || fail "$1 的 SHA-256 不匹配。"
}

parse() {
    perl -MJSON::PP -e '
        use strict;
        use warnings;
        my ($file, $tag) = @ARGV;
        open my $fh, "<:raw", $file or exit 1;
        local $/;
        my $json = JSON::PP->new->utf8->allow_bignum;
        my $doc = eval { $json->decode(<$fh>) };
        exit 1 unless ref $doc eq "HASH"
            && $json->encode([$doc->{schema_version}]) eq "[1]";
        sub is_digest { defined $_[0] && !ref $_[0] && $_[0] =~ /\A[a-f0-9]{64}\z/ }
        my $release = $doc->{tag};
        exit 1 unless defined $release && !ref $release
            && $release =~ /\Av(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\z/;
        if (!defined $tag) {
            exit 1 unless is_digest($doc->{manifest_sha256});
            print "$release $doc->{manifest_sha256}\n";
        } else {
            exit 1 unless $release eq $tag && ref $doc->{assets} eq "ARRAY";
            my @installer = grep { ref $_ eq "HASH" && ($_->{name} // "") eq "install.sh" } @{$doc->{assets}};
            exit 1 unless @installer == 1 && ($installer[0]{kind} // "") eq "installer"
                && is_digest($installer[0]{sha256});
            print "$installer[0]{sha256}\n";
        }
    ' "$@"
}

fetch latest.json "$mirror/releases/latest.json"
release=$(parse "$dir/latest.json") || fail 'latest.json 无效：需要支持的 schema、稳定版 tag 和清单摘要。'
tag=${release%% *}
fixed=$download_base/$tag
fetch manifest.json "$fixed/manifest.json"
verify manifest.json "${release#* }"
installer_digest=$(parse "$dir/manifest.json" "$tag") \
    || fail 'manifest.json 无效：需要匹配的 schema、tag 和唯一有效的 install.sh 条目。'
fetch install.sh "$fixed/install.sh"
verify install.sh "$installer_digest"

# The existing installer uses curl -L. Scope a no-redirect curl config to its
# process so an unexpected mirror redirect cannot send a request to another host.
printf '%s\n' 'max-redirs = 0' > "$dir/.curlrc"
CURL_HOME="$dir" HOLON_DOWNLOAD_BASE="$download_base" \
    sh "$dir/install.sh" --version "$tag" --no-app </dev/null

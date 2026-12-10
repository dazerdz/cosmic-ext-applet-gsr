name := 'cosmic-ext-applet-gsr'
appid := 'io.github.dazerdz.CosmicExtAppletGsr'

rootdir := ''
prefix := env('PREFIX', '/usr')

appdata := appid + '.metainfo.xml'
desktop := appid + '.desktop'

base-dir := absolute_path(clean(rootdir / prefix))
share-dir := env('COSMIC_GSR_SHARE_DIR', base-dir / 'share')
data-home := env('XDG_DATA_HOME', env('HOME') / '.local/share')
cargo-target-dir := env('CARGO_TARGET_DIR', 'target')
appdata-dst := share-dir / 'metainfo' / appdata
bin-dst := base-dir / 'bin' / name
desktop-dst := share-dir / 'applications' / desktop
icon-dst := share-dir / 'icons' / 'hicolor' / 'scalable' / 'apps' / appid + '.svg'
icon-symbolic-dst := share-dir / 'icons' / 'hicolor' / 'scalable' / 'apps' / appid + '-symbolic.svg'

default: build-release

clean:
    cargo clean

build-debug *args:
    cargo build {{args}}

build-release *args: (build-debug '--release' args)

build-offline *args:
    cargo build --release --locked --offline {{args}}

check *args:
    cargo clippy --all-targets --all-features {{args}}

run *args:
    env RUST_BACKTRACE=full cargo run --release {{args}}

install:
    install -Dm0755 "{{ cargo-target-dir / 'release' / name }}" "{{bin-dst}}"
    install -Dm0644 "{{ cargo-target-dir / 'xdgen' / 'app.desktop' }}" "{{desktop-dst}}"
    install -Dm0644 "{{ cargo-target-dir / 'xdgen' / 'app.metainfo.xml' }}" "{{appdata-dst}}"
    install -Dm0644 resources/icon.svg "{{icon-dst}}"
    install -Dm0644 resources/icon-symbolic.svg "{{icon-symbolic-dst}}"

install-user: build-release
    COSMIC_GSR_SHARE_DIR="{{ data-home }}" {{just_executable()}} prefix="{{ env('HOME') / '.local' }}" install
    EXEC_MATCH="Exec={{name}}" EXEC_REPL="Exec={{ env('HOME') / '.local/bin' / name }}" awk '{ print ($0 == ENVIRON["EXEC_MATCH"]) ? ENVIRON["EXEC_REPL"] : $0 }' "{{ data-home / 'applications' / desktop }}" > "{{ data-home / 'applications' / desktop }}.tmp" && mv "{{ data-home / 'applications' / desktop }}.tmp" "{{ data-home / 'applications' / desktop }}"
    -gtk-update-icon-cache -f -t "{{ data-home / 'icons/hicolor' }}" 2>/dev/null || true
    -update-desktop-database "{{ data-home / 'applications' }}" 2>/dev/null || true

uninstall:
    rm -f "{{bin-dst}}" "{{desktop-dst}}" "{{appdata-dst}}" "{{icon-dst}}" "{{icon-symbolic-dst}}"

uninstall-user:
    COSMIC_GSR_SHARE_DIR="{{ data-home }}" {{just_executable()}} prefix="{{ env('HOME') / '.local' }}" uninstall
    -gtk-update-icon-cache -f -t "{{ data-home / 'icons/hicolor' }}" 2>/dev/null || true
    -update-desktop-database "{{ data-home / 'applications' }}" 2>/dev/null || true

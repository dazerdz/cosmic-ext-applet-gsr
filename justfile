name := 'cosmic-ext-applet-gsr'
appid := 'io.github.dazerdz.CosmicExtAppletGsr'

rootdir := ''
prefix := env('PREFIX', '/usr')

appdata := appid + '.metainfo.xml'
desktop := appid + '.desktop'

base-dir := absolute_path(clean(rootdir / prefix))
cargo-target-dir := env('CARGO_TARGET_DIR', 'target')
appdata-dst := base-dir / 'share' / 'metainfo' / appdata
bin-dst := base-dir / 'bin' / name
desktop-dst := base-dir / 'share' / 'applications' / desktop
icon-dst := base-dir / 'share' / 'icons' / 'hicolor' / 'scalable' / 'apps' / appid + '.svg'
icon-symbolic-dst := base-dir / 'share' / 'icons' / 'hicolor' / 'scalable' / 'apps' / appid + '-symbolic.svg'

default: build-release

clean:
    cargo clean

build-debug *args:
    cargo build {{args}}

build-release *args: (build-debug '--release' args)

build-offline *args:
    cargo build --release --locked --offline {{args}}

check *args:
    cargo clippy --all-features {{args}}

run *args:
    env RUST_BACKTRACE=full cargo run --release {{args}}

install:
    install -Dm0755 {{ cargo-target-dir / 'release' / name }} {{bin-dst}}
    install -Dm0644 {{ 'target' / 'xdgen' / 'app.desktop' }} {{desktop-dst}}
    install -Dm0644 {{ 'target' / 'xdgen' / 'app.metainfo.xml' }} {{appdata-dst}}
    install -Dm0644 resources/icon.svg {{icon-dst}}
    install -Dm0644 resources/icon-symbolic.svg {{icon-symbolic-dst}}

install-user: build-release
    just prefix="{{ env('HOME') / '.local' }}" install
    sed -i "s|^Exec={{name}}|Exec={{ env('HOME') / '.local/bin' / name }}|" "{{ env('HOME') / '.local/share/applications' / desktop }}"
    -gtk-update-icon-cache -f -t "{{ env('HOME') / '.local/share/icons/hicolor' }}" 2>/dev/null || true
    -update-desktop-database "{{ env('HOME') / '.local/share/applications' }}" 2>/dev/null || true

uninstall:
    rm -f {{bin-dst}} {{desktop-dst}} {{appdata-dst}} {{icon-dst}} {{icon-symbolic-dst}}

uninstall-user:
    just prefix="{{ env('HOME') / '.local' }}" uninstall

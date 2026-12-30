# the alloy service, command line and session helper, and the control panel as
# a sub-package. built with cargo straight from crates.io (Cargo.lock pins the
# versions), so the build needs network access. fine for this repository, not
# for fedora proper. the version is the cargo workspace's, which
# build-native.sh passes in, so the rpm and `alloyctl --version` agree.
%bcond manager 1
%global debug_package %{nil}

Name:           alloyd
Version:        %{alloy_version}
Release:        3%{?dist}
Summary:        Control service for the HP Googlebook's thermal profiles, glow bar and touchpad
License:        GPL-3.0-or-later
URL:            %{quartz_url}
Source0:        alloy-%{version}.tar.gz
ExclusiveArch:  aarch64

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  systemd-rpm-macros
%{?systemd_requires}
Requires:       dbus-common
Requires:       python3
# the thermal daemon used to be a package of its own
Obsoletes:      googlebook-thermal < 0.2.0
# the sound-reactive glow bar mode records the playing audio with pw-record
Recommends:     pipewire-utils

%description
alloyd puts the Googlebook's own controls on the system bus, so someone logged
in at the laptop can use them without root: thermal profiles, custom fan and
throttling curves, following the desktop's power profile, and the glow bar
with its modes, notification lights and sound reaction, and the touchpad's
haptic strength. alloyctl is the
command line for it, and alloy-agent is the per-user helper that tells alloyd
about notifications and sound.

The package also carries quartz-thermal, the daemon that does the
throttling: mainline has no thermal policy for this laptop, so it caps cpu and
gpu frequency and raises the fans by temperature, following the profile alloyd
picks.

%if %{with manager}
%package -n alloy-manager
Summary:        Alloy, the control panel for the HP Googlebook
Requires:       alloyd = %{version}-%{release}
BuildRequires:  gcc-c++
BuildRequires:  clang
BuildRequires:  libxkbcommon-devel
BuildRequires:  libxkbcommon-x11-devel
BuildRequires:  libxcb-devel
BuildRequires:  fontconfig-devel
BuildRequires:  freetype-devel
BuildRequires:  openssl-devel
# gpui draws with vulkan and loads it at run time, so rpm can't see the dependency
Requires:       vulkan-loader
Requires:       mesa-vulkan-drivers

%description -n alloy-manager
A desktop control panel for alloyd: thermal profiles and curves, temperatures,
fans, battery, the glow bar and the touchpad's haptic strength.
%endif

%prep
%autosetup -n alloy-%{version}

%build
cargo build --release --locked -p alloyd -p alloyctl -p alloy-agent
%if %{with manager}
cargo build --release --locked -p alloy-manager
%endif

%install
install -Dm755 target/release/alloyd %{buildroot}%{_libexecdir}/alloyd
install -Dm755 target/release/alloy-agent %{buildroot}%{_libexecdir}/alloy-agent
install -Dm755 target/release/alloyctl %{buildroot}%{_bindir}/alloyctl
install -Dm644 alloyd.toml %{buildroot}%{_datadir}/alloyd/alloyd.toml
install -Dm644 alloyd.service %{buildroot}%{_unitdir}/alloyd.service
install -Dm644 alloy-agent.service %{buildroot}%{_userunitdir}/alloy-agent.service
install -Dm644 org.alloy.Daemon.conf %{buildroot}%{_datadir}/dbus-1/system.d/org.alloy.Daemon.conf
install -d %{buildroot}%{_presetdir} %{buildroot}%{_userpresetdir} %{buildroot}%{_sharedstatedir}/alloyd
printf 'enable alloyd.service\nenable quartz-thermal.service\n' > %{buildroot}%{_presetdir}/80-alloyd.preset
install -Dm755 thermal/quartz-thermal %{buildroot}%{_bindir}/quartz-thermal
install -Dm644 thermal/config.toml %{buildroot}%{_datadir}/quartz-thermal/config.toml
install -Dm644 thermal/quartz-thermal.service %{buildroot}%{_unitdir}/quartz-thermal.service
install -d %{buildroot}%{_sharedstatedir}/quartz-thermal
echo 'enable alloy-agent.service' > %{buildroot}%{_userpresetdir}/80-alloyd.preset
%if %{with manager}
install -Dm755 target/release/alloy-manager %{buildroot}%{_bindir}/alloy-manager
install -Dm644 alloy-manager.desktop %{buildroot}%{_datadir}/applications/alloy-manager.desktop
install -Dm644 alloy-manager.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/alloy-manager.svg
%endif

%pre
# the chosen profile and custom curves, kept under the daemon's old name
if [ -d %{_sharedstatedir}/googlebook-thermal ] && [ ! -e %{_sharedstatedir}/quartz-thermal ]; then
    cp -a %{_sharedstatedir}/googlebook-thermal %{_sharedstatedir}/quartz-thermal
fi
if [ -f %{_sysconfdir}/googlebook-thermal.toml ] && [ ! -e %{_sysconfdir}/quartz-thermal.toml ]; then
    cp -a %{_sysconfdir}/googlebook-thermal.toml %{_sysconfdir}/quartz-thermal.toml
fi

%post
%systemd_post alloyd.service quartz-thermal.service
%systemd_user_post alloy-agent.service

%preun
%systemd_preun alloyd.service quartz-thermal.service
%systemd_user_preun alloy-agent.service

%postun
%systemd_postun_with_restart alloyd.service quartz-thermal.service
%systemd_user_postun_with_restart alloy-agent.service

# the old thermal package stops and disables the daemon on its way out, and
# nothing else on this laptop throttles
%triggerpostun -- googlebook-thermal
systemctl preset quartz-thermal.service > /dev/null 2>&1 || :
systemctl start quartz-thermal.service > /dev/null 2>&1 || :

%files
%license LICENSE NOTICE
%{_libexecdir}/alloyd
%{_libexecdir}/alloy-agent
%{_bindir}/alloyctl
%{_datadir}/alloyd/
%{_unitdir}/alloyd.service
%{_userunitdir}/alloy-agent.service
%{_datadir}/dbus-1/system.d/org.alloy.Daemon.conf
%{_presetdir}/80-alloyd.preset
%{_userpresetdir}/80-alloyd.preset
%dir %{_sharedstatedir}/alloyd
%{_bindir}/quartz-thermal
%{_datadir}/quartz-thermal/
%{_unitdir}/quartz-thermal.service
%dir %{_sharedstatedir}/quartz-thermal

%if %{with manager}
%files -n alloy-manager
%{_bindir}/alloy-manager
%{_datadir}/applications/alloy-manager.desktop
%{_datadir}/icons/hicolor/scalable/apps/alloy-manager.svg
%endif

%changelog
* Thu Dec 31 2026 Quartz packagers - 0.3.0-3
- ships its licence and notice, and names them on the about page

* Thu Dec 31 2026 Quartz packagers - 0.3.0-2
- carries the thermal daemon, now quartz-thermal, which was the
  googlebook-thermal package
- touchpad haptic strength: alloyd keeps it and writes it again after a
  restart or resume, alloyctl touchpad haptics, a slider in the manager

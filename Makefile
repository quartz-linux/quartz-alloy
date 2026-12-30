# build as yourself, install as root:
#   cargo build --release && sudo make install
# then, for each desktop user: systemctl --user enable --now alloy-agent

DESTDIR ?=
BINARIES := alloyd alloyctl alloy-agent
PACKAGES := $(addprefix -p ,$(BINARIES))

build:
	cargo build --release --locked $(PACKAGES)

install:
	install -D -m 755 target/release/alloyd $(DESTDIR)/usr/libexec/alloyd
	install -D -m 755 target/release/alloy-agent $(DESTDIR)/usr/libexec/alloy-agent
	install -D -m 755 target/release/alloyctl $(DESTDIR)/usr/bin/alloyctl
	install -D -m 644 alloyd.toml $(DESTDIR)/usr/share/alloyd/alloyd.toml
	install -D -m 644 alloyd.service $(DESTDIR)/etc/systemd/system/alloyd.service
	install -D -m 644 alloy-agent.service $(DESTDIR)/usr/lib/systemd/user/alloy-agent.service
	install -D -m 644 org.alloy.Daemon.conf $(DESTDIR)/etc/dbus-1/system.d/org.alloy.Daemon.conf
ifeq ($(DESTDIR),)
	restorecon /usr/libexec/alloyd /usr/libexec/alloy-agent /usr/bin/alloyctl \
		/etc/systemd/system/alloyd.service /usr/lib/systemd/user/alloy-agent.service \
		/etc/dbus-1/system.d/org.alloy.Daemon.conf
	systemctl daemon-reload
	systemctl enable alloyd
	systemctl restart alloyd
endif

.PHONY: build install

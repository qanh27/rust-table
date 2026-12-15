# rust-table: shortcuts for the scripts.
.PHONY: app app-native dmg icon

# rust-table.app, universal, in target/app.
app:
	scripts/build-app.sh

# This Mac's architecture only (faster, for trying a bundle).
app-native:
	ARCH=native scripts/build-app.sh

# The .dmg of target/app/rust-table.app.
dmg: app
	scripts/build-dmg.sh

# The icon from its source (needs rsvg-convert).
icon:
	scripts/make-icon.py

# Hall pass (screentra.hall-pass)

This package contains no executable code. Installing and enabling it switches on the hall-pass
dashboard and **E-Paper Hall Pass** template type that are built into the Screentra Cast core
(`src/hall_pass`). Ships **disabled**, like `screentra.esign-bridge`, so existing installs see
no new sidebar item or template tab until an administrator enables it
(System → Add-ons → Signed add-on packages).

* Non-emergency hallway traffic only. Emergencies use phones, radios, student cell phones, and
  the classroom two-way PA system.
* Default display: Santek EZ Sign 4.2" 2-color monochrome (`SE0420C1`), 400 × 300 px, 1-bit B/W.
* Writer transport is pluggable. `none_download` (PNG preview and download) is active so badges
  can be tested with Santek's mobile app. Hardware NFC writers (including ACS ACR1552U-MF bench
  testing) are not implemented in this package.

See `docs/hall-pass.md` in the Screentra Cast repository.

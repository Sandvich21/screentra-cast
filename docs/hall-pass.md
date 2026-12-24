# Hall pass (`screentra.hall-pass`)

For Screentra Cast administrators. The add-on package is `screentra.hall-pass`; its code is built into the signage server.

## Scope

Hall pass is a **non-emergency** student hallway traffic tool: destinations, capacity caps, expected-return timers, overdue flags, and e-paper badge images. Emergencies stay on phones, radios, student cell phones, and the classroom two-way PA system.

## Enable

The package ships disabled. After the signed seed is installed, open **System → Add-ons → Signed add-on packages**, enable `screentra.hall-pass`, then use the **Hall Pass** sidebar item. The **E-Paper Hall Pass** tab on Templates appears only while the add-on is on.

## Display

Default preset: Santek EZ Sign 4.2" 2-color monochrome (`SE0420C1`), 400 × 300 px, strict `#000000` / `#FFFFFF`, threshold mode. Optional dither. Secondary presets: 2.9" (296 × 128), 4.2" B/W/Red, and custom width × height.

Student identifier on the rendered badge defaults to **first name + last initial**. Initials / pass ID and full name are also available. Medical or counseling notes are never drawn on the badge.

Return / check-in writes an idle **CHECKED IN / AVAILABLE** image so a battery-free badge does not keep showing the student's name.

## Writer transport

`none_download` is active: preview and download the exact PNG (and the 15,000-byte packed 1 bpp buffer for 400 × 300 monochrome) and load it with Santek's mobile app. NFC writer drivers, including ACS ACR1552U-MF, are not implemented yet (hardware bench test planned).

## Packaging

The package is packed and signed with the first-party add-on release key at release time (`tools/pack-first-party-addons.sh`) and shipped in `addon-seed/`. Do not commit signing keys. CI validates the unsigned manifest the same way as the other first-party packages.

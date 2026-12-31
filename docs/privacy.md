# Nightport Privacy Policy

Last updated: December 31, 2026

Nightport is a desktop app that shows, records and replays the picture and sound from a capture card. It is published by Razzamatazm.

**In short: Nightport does not collect your data. It has no account, no ads and no analytics, and what you record stays on your computer. The only thing it uses the internet for is updates, and only if you ask it to.**

## What Nightport uses, and why

Nightport uses the following on your computer to do its job. None of it is sent to us or to anyone else.

- **Capture card video and sound**, to show and play them, and to record them when you ask. Your computer treats a capture card as a camera and a microphone, so it may ask for permission to use both.
- **Webcam**, only while you have the webcam inset turned on, or if you pick a webcam in Settings in place of a capture card.
- **Microphone**, only if you choose one in Settings. Nightport then uses it to record your voice, to show its level while Settings is open, and to include it in instant replay while a session is running.
- **Names and identifiers of your video, audio and display devices**, to list them and remember the ones you chose.

## Checking for updates

Nightport looks for a newer version only when you press **Check now**, or once a day if you say yes when it asks, or turn that on in Settings. It is off until you do.

A check asks GitHub, where Nightport is published, for the latest version. The request holds the app's name and, on a Mac, its version. It holds nothing about you, your devices or your recordings. As with any website, GitHub sees your IP address, and handles it under its [privacy statement](https://docs.github.com/site-policy/privacy-policies/github-privacy-statement). We do not receive it. On a Mac, an update you choose to install is downloaded from GitHub too.

The version from the Microsoft Store has no such check. The Store updates it, and it does not connect to the internet at all.

## What Nightport saves on your computer

- **Recordings and screenshots**, when you make them, in your Videos (or Movies) and Pictures folders, or in folders you choose. They can include your webcam and microphone if you turned those on.
- **Instant replay**, if you turn it on. The rolling buffer holds 15 to 120 seconds in memory. Opening Live rewind copies that stretch, including any recorded microphone and webcam, to `nightport-rewind-*/buffer.mp4` in the system temporary folder. On Mac, Nightport also writes temporary picture and sound tracks there (`nightport-replay-*.mp4`) while making the copy. It deletes the tracks when the copy is ready and the copy when review and export finish.
- **FFmpeg** reads the copy locally for playback and clip export. Nightport downloads use only the helper they include. The portable Windows app extracts `nightport-ffmpeg-*/ffmpeg.exe` in the same temporary folder once per run and removes it on quit. A crash or forced quit can leave the helper, tracks or buffer copy behind. With `NIGHTPORT_DATA_DIR` set, these temporary files go there instead. Without it, `--ui-shot` uses `nightport-test` in the system temporary folder.
- **Clips** stay in your recordings folder. Nightport reserves recording, replay and clip names with hidden `.Nightport …mp4.lock` folders containing a locked `nightport.owner` file. The first save to a folder each session clears abandoned reservations in the background, leaving empty markers from older versions alone. For clips, Nightport also writes `.nightport-export-*.mp4` alongside a matching `.lock` file, then renames the finished clip and removes the locks. After a crash, the next export in that folder removes abandoned pairs.
- **Your settings**, such as the chosen devices, folders, picture and sound options, and when it last looked for an update.

## Storage and security

Your recordings, screenshots and settings are ordinary files on your computer. Nightport does not encrypt them, so they are protected by your computer's own security. If you save them to a folder that a service such as OneDrive or iCloud syncs, that service will copy them under its own privacy policy.

## Sharing

Nightport does not share your information with anyone. If you share a recording yourself, what happens to it is up to you and the service you use.

If you get Nightport from an app store, the store may collect information such as downloads, purchases and crash reports under its own privacy policy, and may show us summaries or reports. For the Microsoft Store, see the [Microsoft Privacy Statement](https://privacy.microsoft.com/privacystatement).

If you contact us through GitHub Issues, what you write is public, along with your GitHub username. Please leave out anything private. We use it only to reply and to fix problems you report. GitHub handles it under its own [privacy statement](https://docs.github.com/site-policy/privacy-policies/github-privacy-statement).

## Your choices

- Turn camera or microphone access on or off in your computer's privacy settings. Without camera access, Nightport cannot show your capture card.
- Turn the webcam, microphone, instant replay and the daily check for updates on or off in Nightport at any time.
- View, move or delete your recordings and screenshots like any other files. They stay on your computer if you uninstall Nightport.

We hold no copy of any of this, so there is nothing for us to look up or delete. You can edit what you post on GitHub, and ask us there to delete an issue you opened.

## Children

Nightport does not collect information from anyone, including children.

## Changes

If Nightport starts handling information differently, we will update this page and the date at the top before or when that version is released.

## Contact

Questions about this policy or about Nightport: open an issue at <https://github.com/razzamatazm/nightport/issues>. Issues are public.

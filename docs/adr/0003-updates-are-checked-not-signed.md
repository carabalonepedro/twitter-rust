# Updates are checked against a checksum, not a signature

The updater compares the downloaded executable with the `SHA256SUMS.txt` published in the same release, and installs nothing if they differ or the file is missing. This catches damaged and incomplete downloads.

It does not protect against a compromised GitHub account or release: whoever can replace the executable can replace the checksum. A signature (Tauri's updater or minisign) would, at the cost of keeping a private key safe and out of the repository. If the app gets a wider audience, reopen this.

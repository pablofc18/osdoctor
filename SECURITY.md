# Security policy

## Supported versions

Only the latest release of osdoctor receives security fixes. Older releases
are not patched; update to the latest release listed on the
[Releases page](https://github.com/pablofc18/osdoctor/releases).

## What counts as a security problem

osdoctor is designed to be read-only and to run only fixed commands, without
root. Report it privately if it lets someone:

- **Put escape sequences or other control characters in its output**, from data
  it read, such as a unit name, a file name or a config value, so the text
  changes a terminal or what a user copies and pastes.
- **Run a command or a program** that the system's state or a user's files chose,
  or pass such data to a shell.
- **Hang**: make osdoctor wait forever on something another process or a user
  can trigger, instead of reporting the problem and finishing.
- **Write** anything: a file, a setting or a system state. osdoctor writes only to
  its own standard output and standard error.

A wrong result, such as a false warning or a missing check, is an ordinary bug.
Report it in a public issue.

## How to report a vulnerability

Report it privately through the repository's **Security** tab:

1. Open the [Security tab](https://github.com/pablofc18/osdoctor/security).
2. Choose **Report a vulnerability**.
3. Describe the problem, with the osdoctor version (`osdoctor version`), the
   steps to reproduce it and the output you saw.

Please do not open a public issue or a pull request for a vulnerability until a
fix is released.

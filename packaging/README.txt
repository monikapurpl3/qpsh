qpsh @VERSION@ for 64-bit Windows

A bash-compatible shell, GNU make, the usual Unix tools and a library manager
in one native program. It needs a processor with AVX2: Intel's since 2013
(not every Pentium and Celeron), AMD's since 2015.

Install: open a terminal in this folder and run

    .\qpsh.exe --install

This copies qpsh.exe to %USERPROFILE%\.qpsh\bin and gives it the names of its
tools (sh, make, ls...). It doesn't change your PATH: it prints the command
that does.

Update: the same, with a newer qpsh.exe.

Remove: delete %USERPROFILE%\.qpsh, and its entry in your PATH.

Documentation: https://github.com/monikapurpl3/qpsh/wiki
Licences: LICENSE and THIRD-PARTY.txt

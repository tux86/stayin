# Records docs/demo.gif from the built-in demo. Run from the repo root:
#   cargo build --release && vhs docs/demo.tape
Output docs/demo.gif

Set Shell bash
Set FontSize 15
Set Width 1180
Set Height 470
Set Padding 16
Set Theme "Catppuccin Mocha"
Set TypingSpeed 60ms

Env STAYIN_DEMO "1"
Env PS1 "$ "

Hide
Type "export PATH=$PWD/target/release:$PATH && clear" Enter
Show

Type "stayin" Sleep 400ms Enter
Sleep 2.5s

# Walk the list; the details follow the cursor.
Down Sleep 700ms
Down Sleep 700ms
Sleep 800ms

# Renew an expired session.
Type "r" Sleep 2.5s

# Keep it alive from now on.
Space Sleep 1.5s

# A session whose login has run out: sign in from here.
Down Sleep 500ms
Down Sleep 500ms
Down Sleep 800ms
Type "r" Sleep 9s

Type "q" Sleep 600ms

Type "stayin ls" Sleep 400ms Enter
Sleep 3.5s

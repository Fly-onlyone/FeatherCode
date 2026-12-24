# The marks that tell Feather where the prompt ends and what ran (OSC 133). Bash reads this file
# instead of ~/.bashrc, so the files of the user come first.
if [ -n "${FEATHER_LOGIN_SHELL-}" ]; then
  # --init-file and --login exclude each other. These are the files of a login shell.
  if [ -r /etc/profile ]; then . /etc/profile; fi
  if [ -r ~/.bash_profile ]; then
    . ~/.bash_profile
  elif [ -r ~/.bash_login ]; then
    . ~/.bash_login
  elif [ -r ~/.profile ]; then
    . ~/.profile
  fi
elif [ -r ~/.bashrc ]; then
  . ~/.bashrc
fi
unset FEATHER_LOGIN_SHELL

# PS0, which says when a command starts, came with Bash 4.4.
if ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404)) && shopt -q promptvars &&
  [ -z "${__feather_end-}" ] && [ -n "${FEATHER_SHELL_ID-}" ]; then
  __feather_id=$FEATHER_SHELL_ID
  # A shell that is started in this one gets none of these, so it has no marks.
  __feather_end=$'\e]133;B;aid='$__feather_id$'\a'
  __feather_run=$'\e]133;C;aid='$__feather_id$'\a'
  __feather_path=
  __feather_number=

  __feather_encode() {
    REPLY=${1//%/%25}
    REPLY=${REPLY//;/%3B}
    REPLY=${REPLY//$'\e'/%1B}
    REPLY=${REPLY//$'\a'/%07}
    REPLY=${REPLY//$'\r'/%0D}
    REPLY=${REPLY//$'\n'/%0A}
  }

  __feather_prompt() {
    local status=$? REPLY entry number line marks
    # Something else may have set the prompt anew.
    if [[ $PS1 != *__feather_end* ]]; then PS1+='\[${__feather_end-}\]'; fi
    if [[ ${PS0-} != *__feather_run* ]]; then PS0="${PS0-}"'${__feather_run-}'; fi

    marks=$'\e]133;D'
    # The history of the shell knows which lines the user does not want to keep.
    entry=$(HISTTIMEFORMAT= builtin history 1 2>/dev/null)
    entry=${entry#"${entry%%[0-9]*}"}
    number=${entry%%[!0-9]*}
    line=${entry#"$number"}
    line=${line:2}
    if [[ -n $__feather_number && $number != "$__feather_number" ]] && ((${#line} < 4000)); then
      __feather_encode "$line"
      marks+=';cmdline_url='$REPLY
    fi
    __feather_number=${number:-0}
    __feather_encode "$PWD"
    marks+=';aid='$__feather_id$'\a\e]133;A;cwd='$REPLY';aid='$__feather_id$'\a'
    if [[ $PATH != "$__feather_path" ]] && ((${#PATH} < 16000)); then
      __feather_path=$PATH
      __feather_encode "$PATH"
      marks+=$'\e]133;P;path='$REPLY';aid='$__feather_id$'\a'
    fi
    builtin printf '%s' "$marks"
    return $status
  }

  : "${PROMPT_COMMAND=}"
  if [[ ${PROMPT_COMMAND@a} == *a* ]]; then
    PROMPT_COMMAND+=(__feather_prompt)
  else
    PROMPT_COMMAND="${PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}__feather_prompt"
  fi
fi
unset FEATHER_SHELL_ID

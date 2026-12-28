# Git aliases for the terminal's command lenses, read by the zsh and the bash
# integration (with aliases off) and written for both.

# The commands git runs itself, one per line, which it prefers to aliases:
# asked for once, at the first `git` command.
_ksi_git_commands=

# With `TERN_LENSES=1`, command line `$1` with the git alias it runs spelled
# out, in `_ksi_git_line`, or empty when it runs none: only git knows `git st`
# runs `git status`. Plain `git <name> …` lines only; `!` aliases run a shell.
# Each `||` also keeps a failure from firing the user's ERR trap.
_ksi_git_alias() {
	_ksi_git_line=
	[[ ${TERN_LENSES-} == 1 && $1 == 'git '* && $1 != *[$'\n'\|\;\&\<\>]* ]] || return 0
	builtin local rest="${1#git }" name value
	builtin local -i depth
	# An alias may name another, so look a few deep.
	for (( depth = 0; depth < 5; depth++ )); do
		rest=${rest#"${rest%%[![:blank:]]*}"}
		name=${rest%%[[:blank:]]*}
		[[ $name == [[:alnum:]]* && $name != *[![:alnum:]-]* ]] || break
		[[ -n $_ksi_git_commands ]] ||
			_ksi_git_commands=$(command git --list-cmds=builtins,main 2>/dev/null) || break
		[[ $'\n'$_ksi_git_commands$'\n' != *$'\n'"$name"$'\n'* ]] || break
		# git also runs a `git-<name>` on PATH rather than the alias.
		if [[ -n ${ZSH_VERSION-} ]]; then
			! builtin whence -p "git-$name" >/dev/null 2>&1 || break
		else
			! builtin type -P "git-$name" >/dev/null 2>&1 || break
		fi
		value=$(command git config --get "alias.$name" 2>/dev/null) || break
		[[ -n $value && $value != '!'* && $value != *$'\n'* ]] || break
		rest=$value${rest#"$name"}
		_ksi_git_line="git $rest"
	done
	return 0
}

# Whether a lens shows natively all that git command `$1` with arguments `$2`…
# (the words of an alias, quotes included) would page. An alias pages unless it
# does, so only what the lenses are known to read counts: any other option, or a
# word the shell still changes, means no. An option belongs here only if the git
# lenses open for it and read what it prints.
_ksi_git_viewed() {
	builtin local sub=${1-} lens arg stem format= config=
	builtin local -i files=0 graph=0 listing=0 operands=0 internal=0
	(( ! $# )) || builtin shift
	case $sub in
		log|show|reflog|blame|shortlog|diff|branch|tag) lens=git.$sub ;;
		grep) lens=search.grep ;;
		stash)
			lens=git.stash sub=stash-${1-}
			(( ! $# )) || builtin shift
			[[ $sub == stash-list || $sub == stash-show ]] || return 1
			;;
		*) return 1 ;;
	esac
	# Lenses turned off one by one.
	[[ " ${TERN_LENSES_OFF-} " != *" $lens "* ]] || return 1

	for arg in "$@"; do
		if [[ $arg == -- ]]; then
			# Only paths follow, unless this is inside quotes, which bash's
			# words split.
			[[ "$*" == *[\'\"]* ]] || break
			return 1
		fi
		case $arg in
			*[\$\`]*|[\\\{]*|[\'\"][-\\\{\'\"]*) return 1 ;;
			-*) ;;
			*)
				operands+=1
				case $sub in
					reflog)
						case $arg in
							expire|delete|exists|drop|list|write) return 1 ;;
						esac
						;;
					show)
						# A file reads as code, a commit as a card; a tree
						# or a bare blob as neither.
						case $arg in
							:/*|*'^{'*) return 1 ;;
							*:*) ;;
							*) command git rev-parse -q --verify "$arg^{commit}" >/dev/null 2>&1 || return 1 ;;
						esac
						;;
				esac
				continue
				;;
		esac
		# `-n5` counts as `-n`, `-5` as `-`.
		stem=${arg%%[0-9]*}
		[[ ${arg#"$stem"} == *[!0-9]* ]] || arg=$stem

		case $arg in
			--color|--color=*|--no-color) continue ;;
		esac
		# Which commits to show, and how their dates and refs read.
		case $sub in
			log|show|reflog|shortlog|stash-list)
				case $arg in
					-|-n|-i|-E|-F|-P|--max-count|--max-count=*|--skip|--skip=*) continue ;;
					--since|--since=*|--after|--after=*|--until|--until=*|--before|--before=*) continue ;;
					--author|--author=*|--committer|--committer=*|--grep|--grep=*) continue ;;
					--regexp-ignore-case|--extended-regexp|--fixed-strings|--perl-regexp) continue ;;
					--all-match|--invert-grep|--merges|--no-merges|--first-parent) continue ;;
					--all|--branches|--branches=*|--tags|--tags=*|--remotes|--remotes=*) continue ;;
					--glob=*|--exclude=*) continue ;;
				esac
				;;
		esac
		case $sub in
			log|show|reflog|stash-list)
				case $arg in
					--decorate|--decorate=*|--no-decorate|--notes|--no-notes) continue ;;
					--date|--date=*|--relative-date|--abbrev-commit|--no-abbrev-commit) continue ;;
				esac
				;;
		esac
		# The formats the lenses read.
		case $sub in
			log|show|reflog)
				case $arg in
					--oneline|--pretty=oneline|--format=oneline) format=1; continue ;;
				esac
				;;
		esac
		case $sub in
			log|show)
				case $arg in
					--pretty|--pretty=short|--pretty=medium|--pretty=full|--pretty=fuller|\
					--format=short|--format=medium|--format=full|--format=fuller)
						format=1; continue ;;
					--numstat|--shortstat) files+=1; continue ;;
					-s|--no-patch) continue ;;
				esac
				;;
		esac
		# What changed, and how changes are found.
		case $sub in
			log|show|diff|stash-show)
				case $arg in
					-p|-u|--patch|--stat|--stat=*|--name-only|--name-status) files+=1; continue ;;
					-w|-b|--ignore-all-space|--ignore-space-change|--ignore-space-at-eol) continue ;;
					--ignore-blank-lines|--ignore-cr-at-eol|--ignore-submodules|--ignore-submodules=*) continue ;;
					-M|-C|--find-renames|--find-renames=*|--find-copies|--find-copies=*) continue ;;
					--no-renames|--find-copies-harder|--diff-filter=*|--no-textconv) continue ;;
					--minimal|--patience|--histogram|--diff-algorithm=*|--indent-heuristic) continue ;;
					-W|--function-context|--color-moved|--color-moved=*|--no-color-moved) continue ;;
					--no-ext-diff) internal=1; continue ;;
				esac
				;;
		esac
		case $sub in
			show|diff|stash-show)
				case $arg in
					-U|--unified=*) continue ;;
				esac
				;;
		esac
		case $sub in
			log)
				case $arg in
					--graph) graph=1; continue ;;
					--reverse|--topo-order|--date-order|--author-date-order|--follow) continue ;;
					--full-history|--simplify-merges|--simplify-by-decoration) continue ;;
					-S|-G|--pickaxe-regex|--pickaxe-all) continue ;;
				esac
				;;
			diff)
				case $arg in
					--cached|--staged|--merge-base|-R) continue ;;
				esac
				;;
			stash-show)
				case $arg in
					--include-untracked|--only-untracked) continue ;;
				esac
				;;
			branch|tag)
				case $arg in
					-l|--list|--contains|--contains=*|--no-contains|--no-contains=*|\
					--merged|--merged=*|--points-at|--points-at=*)
						listing=1; continue ;;
					--no-merged|--no-merged=*|-i|--ignore-case|--sort|--sort=*) continue ;;
				esac
				if [[ $sub == tag ]]; then
					[[ $arg == -n ]] && continue
				elif [[ $arg == --all || $arg == --remotes ]]; then
					listing=1
					continue
				elif [[ $arg == --verbose ]]; then
					continue
				elif [[ $arg == -[varl]* && $arg != -*[!varl]* ]]; then
					[[ $arg != *[arl]* ]] || listing=1
					continue
				fi
				;;
			blame)
				case $arg in
					-w|-M|-C|-L|-L[0-9:/,]*|-l|-e|-n|--root|--show-email|--show-number) continue ;;
					--date|--date=*|--since=*|--ignore-rev|--ignore-rev=*) continue ;;
					--ignore-revs-file|--ignore-revs-file=*) continue ;;
				esac
				;;
			shortlog)
				case $arg in
					--summary|--numbered|--email) continue ;;
				esac
				[[ $arg == -[snec]* && $arg != -*[!snec]* ]] && continue
				;;
			grep)
				case $arg in
					-|-A|-B|-C|--after-context=*|--before-context=*|--context=*|--max-depth=*) continue ;;
					--cached|--untracked|--recurse-submodules|--heading|--break) continue ;;
					--line-number|--ignore-case|--word-regexp|--invert-match|--text|--count) continue ;;
					--extended-regexp|--basic-regexp|--fixed-strings|--perl-regexp) continue ;;
					--files-with-matches|--files-without-match|--name-only) continue ;;
					--and|--or|--not|--all-match) continue ;;
				esac
				[[ $arg == -[niwvaIEFGPelLc]* && $arg != -*[!niwvaIEFGPelLc]* ]] && continue
				;;
		esac
		return 1
	done

	# The user's configuration can change what the lens would have read.
	case $sub in
		log)
			# Lanes beside changes read as neither.
			(( ! graph || ! files )) || return 1
			;;
		branch|tag)
			(( ! operands || listing )) || return 1
			config="column\\.(ui|$sub)"
			;;
		diff)
			(( files < 2 )) || return 1
			config='diff\.submodule'
			if (( ! internal )); then
				[[ -z ${GIT_EXTERNAL_DIFF-} ]] || return 1
				config+='|diff\.(external|.+\.command)'
			fi
			;;
		blame) config='blame\.(blankboundary|markignoredlines|markunblamablelines)' ;;
	esac
	case $sub in
		log|show|reflog|blame) config+="${config:+|}core\\.abbrev" ;;
	esac
	case $sub in
		log|show) [[ -n $format ]] || config+='|format\.pretty' ;;
	esac
	[[ -n $config ]] || return 0
	# Values that change nothing, object names of 7 digits or more included.
	! command git config --get-regexp "^($config)\$" \
		'!^(false|no|off|never|short|medium|full|fuller|[7-9]|[1-9][0-9]+)$' >/dev/null 2>&1
}

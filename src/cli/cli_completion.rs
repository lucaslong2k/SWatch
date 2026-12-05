use super::cli_command::CompletionShell;
use super::cli_command_tree::{COMMAND_TREE, CommandSpec, GLOBAL_FLAGS};

fn global_flag_words() -> String {
    GLOBAL_FLAGS
        .iter()
        .map(|(flag, _)| *flag)
        .collect::<Vec<_>>()
        .join(" ")
}

fn command_words() -> String {
    COMMAND_TREE
        .iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>()
        .join(" ")
}

fn flag_words(spec: &CommandSpec) -> String {
    let mut words: Vec<&str> = spec.flags.to_vec();
    words.extend(GLOBAL_FLAGS.iter().map(|(flag, _)| *flag));
    words.join(" ")
}

fn bash_case_arm(spec: &CommandSpec) -> String {
    let flags = flag_words(spec);
    if spec.subcommands.is_empty() {
        return format!(
            "        {name})\n            COMPREPLY=( $(compgen -W \"{flags}\" -- \"$cur\") )\n            ;;\n",
            name = spec.name
        );
    }
    format!(
        "        {name})\n            if [ \"$COMP_CWORD\" -eq 2 ]; then\n                COMPREPLY=( $(compgen -W \"{subs}\" -- \"$cur\") )\n            else\n                COMPREPLY=( $(compgen -W \"{flags}\" -- \"$cur\") )\n            fi\n            ;;\n",
        name = spec.name,
        subs = spec.subcommands.join(" ")
    )
}

fn generate_bash() -> String {
    let arms: String = COMMAND_TREE.iter().map(bash_case_arm).collect();
    format!(
        "_swatch_complete() {{\n    local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n    local cmd=\"${{COMP_WORDS[1]}}\"\n    COMPREPLY=()\n    if [ \"$COMP_CWORD\" -eq 1 ]; then\n        COMPREPLY=( $(compgen -W \"{commands} {globals}\" -- \"$cur\") )\n        return 0\n    fi\n    case \"$cmd\" in\n{arms}        *)\n            COMPREPLY=( $(compgen -W \"{globals}\" -- \"$cur\") )\n            ;;\n    esac\n    return 0\n}}\ncomplete -F _swatch_complete swatch sw\n",
        commands = command_words(),
        globals = global_flag_words(),
    )
}

fn zsh_escape(text: &str) -> String {
    text.replace('\'', "'\\''").replace(':', "\\:")
}

fn zsh_case_arm(spec: &CommandSpec) -> String {
    let flags = flag_words(spec);
    if spec.subcommands.is_empty() {
        return format!(
            "        {name})\n            compadd -- {flags}\n            ;;\n",
            name = spec.name
        );
    }
    format!(
        "        {name})\n            if (( CURRENT == 3 )); then\n                compadd -- {subs}\n            else\n                compadd -- {flags}\n            fi\n            ;;\n",
        name = spec.name,
        subs = spec.subcommands.join(" ")
    )
}

fn generate_zsh() -> String {
    let descriptions: String = COMMAND_TREE
        .iter()
        .map(|spec| format!("        '{}:{}'\n", spec.name, zsh_escape(spec.summary)))
        .collect();
    let arms: String = COMMAND_TREE.iter().map(zsh_case_arm).collect();
    format!(
        "#compdef swatch sw\n_swatch() {{\n    local -a commands\n    commands=(\n{descriptions}    )\n    if (( CURRENT == 2 )); then\n        _describe -t commands 'lệnh' commands\n        compadd -- {globals}\n        return\n    fi\n    case \"$words[2]\" in\n{arms}        *)\n            compadd -- {globals}\n            ;;\n    esac\n}}\nif [ \"$funcstack[1]\" = \"_swatch\" ]; then\n    _swatch \"$@\"\nelse\n    compdef _swatch swatch sw\nfi\n",
        globals = global_flag_words(),
    )
}

pub fn generate_completion_script(shell: CompletionShell) -> String {
    match shell {
        CompletionShell::Bash => generate_bash(),
        CompletionShell::Zsh => generate_zsh(),
    }
}

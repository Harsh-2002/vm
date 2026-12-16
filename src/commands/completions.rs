//! `vm completions <shell>` - print a completion script for the chosen shell.
//!
//! Install instructions printed to stderr; the script itself goes to stdout
//! so you can pipe it.

use crate::error::Result;
use clap::CommandFactory;
use clap_complete::{generate, Shell};
use std::io;

pub fn run<C: CommandFactory>(shell: Shell) -> Result<()> {
    let mut cmd = C::command();
    let bin = cmd.get_name().to_string();

    // Hint - written to stderr so `vm completions bash > /etc/...` still works clean.
    eprintln!("# Generated vm completions for {shell:?}.");
    eprintln!("# Install hints:");
    match shell {
        Shell::Bash => {
            eprintln!("#   vm completions bash | sudo tee /etc/bash_completion.d/vm > /dev/null");
            eprintln!("#   # or for one shell session: source <(vm completions bash)");
        }
        Shell::Fish => {
            eprintln!("#   vm completions fish > ~/.config/fish/completions/vm.fish");
        }
        Shell::Zsh => {
            eprintln!(
                "#   vm completions zsh | sudo tee /usr/share/zsh/site-functions/_vm > /dev/null"
            );
            eprintln!("#   # or: vm completions zsh > ~/.zfunc/_vm && add to fpath");
        }
        _ => {
            eprintln!("#   Source the output in your shell startup file.");
        }
    }

    generate(shell, &mut cmd, bin, &mut io::stdout());
    Ok(())
}

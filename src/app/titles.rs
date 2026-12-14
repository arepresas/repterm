use crate::gitinfo::expand_home;
use crate::persistence;

pub(super) fn pane_cwd_from_title(title: &str, home: Option<&str>) -> Option<std::path::PathBuf> {
    expand_home(&tab_label(title), home).map(std::path::PathBuf::from)
}

/// Some shells put the current command in the title, so titles get the same
/// credential filter before they reach disk.
pub(super) fn safe_title(title: &str) -> Option<String> {
    let title = title.trim();
    (!title.is_empty() && !persistence::contains_secret(title)).then(|| title.to_owned())
}

pub(super) fn tab_label(title: &str) -> String {
    let title = title.trim();
    let Some(host_path) = title.split_once('@').map(|(_, rest)| rest) else {
        return title.to_owned();
    };
    let Some((_, path)) = host_path.split_once(':') else {
        return title.to_owned();
    };
    let path = path.trim();
    if path.is_empty() {
        title.to_owned()
    } else {
        path.to_owned()
    }
}

pub(super) fn clip_title(title: &str, max_chars: usize) -> String {
    let count = title.chars().count();
    if count <= max_chars {
        return title.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = title.chars().skip(count - keep).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::{clip_title, pane_cwd_from_title, safe_title, tab_label};

    #[test]
    fn clip_title_keeps_short_text() {
        assert_eq!(clip_title("shell", 18), "shell");
    }

    #[test]
    fn clip_title_keeps_path_tail() {
        assert_eq!(clip_title("abcdefghijklmnopqrstuvwxyz", 4), "…xyz");
    }

    #[test]
    fn tab_label_keeps_path_after_user_host() {
        assert_eq!(
            tab_label("overlag@overlag-B550i-GAMING:~/Dev/Perso/repterm"),
            "~/Dev/Perso/repterm"
        );
    }

    #[test]
    fn tab_label_trims_space_after_colon() {
        assert_eq!(tab_label("overlag@host: /tmp"), "/tmp");
    }

    #[test]
    fn tab_label_keeps_plain_path() {
        assert_eq!(tab_label("~/Dev/Perso/repterm"), "~/Dev/Perso/repterm");
    }

    #[test]
    fn pane_cwd_uses_path_from_user_host_title() {
        assert_eq!(
            pane_cwd_from_title("user@host:~/Dev/Perso/repterm", Some("/home/user")),
            Some(std::path::PathBuf::from("/home/user/Dev/Perso/repterm"))
        );
    }

    #[test]
    fn pane_cwd_ignores_shell_and_command_titles() {
        assert_eq!(pane_cwd_from_title("shell 1", Some("/home/user")), None);
        assert_eq!(pane_cwd_from_title("vim", Some("/home/user")), None);
    }

    #[test]
    fn saved_titles_drop_credential_like_text() {
        assert_eq!(
            safe_title(" ~/Dev/repterm "),
            Some("~/Dev/repterm".to_owned())
        );
        assert_eq!(safe_title("AWS_SECRET=xxx"), None);
        assert_eq!(safe_title("ghp_abc"), None);
        assert_eq!(safe_title("   "), None);
    }
}

//! Proving who the user is: key first, then the saved password, then questions.

use std::sync::Arc;

use russh::{
    MethodKind, MethodSet,
    client::{AuthResult, Handle, KeyboardInteractiveAuthResponse as Reply},
    keys::{PrivateKey, PrivateKeyWithHashAlg},
};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use super::{Client, End, Events, LoginKey, Prompt, Question, clean};
use crate::{
    keys::{KeyError, load_private},
    store::Secret,
};

const TRIES: usize = 3;

pub(super) struct Login {
    pub user: String,
    pub password: Option<Secret>,
    pub key: Option<LoginKey>,
    pub passphrase: Option<Secret>,
}

/// What the user typed, offered for saving once it has worked.
#[derive(Default)]
pub(super) struct Typed {
    pub password: Option<Secret>,
}

pub(super) async fn ask(events: &Events, title: &str, from_server: Option<String>, prompts: Vec<Prompt>) -> Result<Vec<Zeroizing<String>>, End> {
    let (reply, answer) = oneshot::channel();
    let question = Question::Prompts {
        title: title.into(),
        from_server,
        prompts,
        reply,
    };
    events.ask(question).await?;
    answer.await.map_err(|_| End::cancelled())
}

async fn ask_hidden(events: &Events, title: &str, text: &str) -> Result<Zeroizing<String>, End> {
    let prompts = vec![Prompt { text: text.into(), echo: false }];
    Ok(ask(events, title, None, prompts).await?.pop().unwrap_or_default())
}

/// `Ok(None)` means carrying on without the key, after telling the user why.
async fn open_key(login: &Login, events: &Events) -> Result<Option<PrivateKey>, End> {
    let path = match &login.key {
        None => return Ok(None),
        Some(LoginKey::Gone) => {
            events.notice("The private key chosen for this server was deleted.".into()).await;
            return Ok(None);
        }
        Some(LoginKey::Stored(key)) => {
            return match key.open() {
                Ok(pair) => Ok(Some(pair.into_private())),
                Err(e) => {
                    events.notice(format!("Private key {} was not used: {e}.", key.name)).await;
                    Ok(None)
                }
            };
        }
        Some(LoginKey::File(path)) => path,
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut passphrase = match login.passphrase.as_ref().map(Secret::reveal) {
        Some(Ok(p)) => Some(p),
        Some(Err(e)) => {
            events.notice(format!("Saved key passphrase: {e}.")).await;
            None
        }
        None => None,
    };
    for _ in 0..=TRIES {
        let (p, secret) = (path.clone(), passphrase.take());
        // Unlocking a key is slow on purpose, so keep it off the network threads.
        let loaded = tokio::task::spawn_blocking(move || load_private(&p, secret.as_ref().map(|s| s.as_str())))
            .await
            .map_err(|_| End::error("reading the private key failed"))?;
        let title = match loaded {
            Ok(key) => return Ok(Some(key)),
            Err(KeyError::NeedsPassphrase) => format!("Passphrase for the key {name}"),
            Err(KeyError::WrongPassphrase) => format!("Wrong passphrase. Try again for the key {name}"),
            Err(e) => {
                events.notice(format!("Private key {name} was not used: {e}.")).await;
                return Ok(None);
            }
        };
        passphrase = Some(ask_hidden(events, &title, "Passphrase").await?);
    }
    events.notice(format!("Private key {name} was not used: wrong passphrase.")).await;
    Ok(None)
}

pub(super) async fn log_in(handle: &mut Handle<Client>, login: Login, events: &Events) -> Result<Typed, End> {
    let user = login.user.clone();
    let mut typed = Typed::default();
    // Asks which methods the server accepts. Some servers let this in outright.
    let mut key_accepted = false;
    let mut methods = match handle.authenticate_none(&user).await? {
        AuthResult::Success => return Ok(typed),
        AuthResult::Failure { remaining_methods, .. } => remaining_methods,
    };

    if methods.contains(&MethodKind::PublicKey)
        && let Some(key) = open_key(&login, events).await?
    {
        let hash = if key.algorithm().is_rsa() {
            // Servers too old to say what they support only know the SHA-1 form.
            handle.best_supported_rsa_hash().await?.flatten()
        } else {
            None
        };
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        match handle.authenticate_publickey(&user, key).await? {
            AuthResult::Success => return Ok(typed),
            AuthResult::Failure { remaining_methods, partial_success } => {
                key_accepted = partial_success;
                if !partial_success {
                    events.notice("The server did not accept the private key.".into()).await;
                }
                methods = remaining_methods;
            }
        }
    }

    let mut saved = match login.password.as_ref().map(Secret::reveal) {
        Some(Ok(p)) => Some(p),
        Some(Err(e)) => {
            events.notice(format!("Saved password: {e}.")).await;
            None
        }
        None => None,
    };

    // The saved password is taken out of `saved` when used, so it is sent at most once.
    if methods.contains(&MethodKind::Password)
        && let Some(password) = saved.take()
    {
        match handle.authenticate_password(&user, password.as_str()).await? {
            AuthResult::Success => return Ok(typed),
            AuthResult::Failure { remaining_methods, partial_success } => {
                if !partial_success {
                    events.notice("The server did not accept the saved password.".into()).await;
                }
                methods = remaining_methods;
            }
        }
    }

    // Some servers offer questions but refuse without asking any. Asking for the password
    // is what is left then.
    let mut no_questions = false;
    let mut attempt = 0;
    while attempt < TRIES {
        let next = if methods.contains(&MethodKind::KeyboardInteractive) && !no_questions {
            let (next, asked) = questions(handle, &user, key_accepted, &mut saved, &mut typed, events).await?;
            if !asked && let Some(remaining) = next {
                no_questions = true;
                methods = remaining;
                continue;
            }
            next
        } else if methods.contains(&MethodKind::Password) {
            let title = if attempt == 0 { format!("Password for {user}") } else { "Wrong password. Try again".into() };
            let password = ask_hidden(events, &title, "Password").await?;
            typed.password = Secret::new(&password).ok();
            match handle.authenticate_password(&user, password.as_str()).await? {
                AuthResult::Success => None,
                AuthResult::Failure { remaining_methods, .. } => Some(remaining_methods),
            }
        } else {
            break;
        };
        match next {
            None => return Ok(typed),
            Some(remaining) => {
                typed.password = None;
                attempt += 1;
                methods = remaining;
            }
        }
    }
    let ways: Vec<&str> = methods.iter().map(<&str>::from).collect();
    Err(End::error(format!("Login failed. The server accepts: {}.", clean(&ways.join(", ")))))
}

/// Shows the server's own questions. `None` means logged in. Also says whether there were any.
async fn questions(
    handle: &mut Handle<Client>,
    user: &str,
    key_accepted: bool,
    saved: &mut Option<Zeroizing<String>>,
    typed: &mut Typed,
    events: &Events,
) -> Result<(Option<MethodSet>, bool), End> {
    let mut asked = false;
    let mut reply = handle.authenticate_keyboard_interactive_start(user, None).await?;
    loop {
        let (name, instructions, prompts) = match reply {
            Reply::Success => return Ok((None, asked)),
            Reply::Failure { remaining_methods, .. } => return Ok((Some(remaining_methods), asked)),
            Reply::InfoRequest { name, instructions, prompts } => (name, instructions, prompts),
        };
        asked |= !prompts.is_empty();
        // A single hidden question is almost always the password. Anything else might be a
        // two-factor code, so the saved password must not be sent. After a key it usually is one.
        let single_hidden = prompts.len() == 1 && !prompts[0].echo;
        let is_password = single_hidden && prompts[0].prompt.to_lowercase().contains("password");
        let answers: Vec<Zeroizing<String>> = if prompts.is_empty() {
            Vec::new()
        } else if let Some(password) = saved.take_if(|_| is_password || single_hidden && !key_accepted) {
            vec![password]
        } else {
            let shown = prompts
                .into_iter()
                .map(|p| Prompt { text: clean(&p.prompt), echo: p.echo })
                .collect();
            let words = clean(&format!("{name}\n{instructions}"));
            let answers = ask(events, &format!("Log in as {user}"), Some(words), shown).await?;
            if is_password {
                typed.password = answers.first().and_then(|a| Secret::new(a).ok());
            }
            answers
        };
        let answers = answers.iter().map(|a| a.to_string()).collect();
        reply = handle.authenticate_keyboard_interactive_respond(answers).await?;
    }
}

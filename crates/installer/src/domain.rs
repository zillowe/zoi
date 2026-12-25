//! Joining an Active Directory domain while installing, so its users can
//! log in from the first start.
//!
//! It is done as realmd does it, but without its service, which cannot run
//! inside the new system yet: `adcli` makes the computer's account, SSSD
//! gets its configuration, and the distribution's own command turns SSSD's
//! logins on.

use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::{Credentials, InstallConfig};
use crate::distro::Distro;
use crate::run::{Runner, command_line};

/// The longest name a computer has in a domain (`NetBIOS`).
const MAX_COMPUTER_NAME: usize = 15;

/// The domain to join. The password is in [`Credentials`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Domain {
    /// Its DNS name (`ad.example.org`).
    pub name: String,
    /// The account allowed to add computers (`Administrator`).
    pub user: String,
    /// Where the computer's account goes
    /// (`OU=Laptops,DC=ad,DC=example,DC=org`); unset: the domain's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_ou: Option<String>
}

impl Domain {
    /// What is wrong with it for a computer called `hostname`.
    #[must_use]
    pub fn problem(&self, hostname: &str) -> Option<String> {
        let label = |l: &str| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        };
        if !self.name.contains('.') || !self.name.split('.').all(label) {
            return Some(format!(
                "'{}' is not a domain's name: write it in full, as \
                 ad.example.org",
                self.name
            ));
        }
        let plain = |text: &str| {
            !text.is_empty()
                && !text.starts_with('-')
                && !text.chars().any(char::is_control)
        };
        if !plain(&self.user)
            || self.computer_ou.as_deref().is_some_and(|ou| !plain(ou))
        {
            return Some(
                "joining a domain needs the name of an account that may add \
                 computers to it"
                    .to_string()
            );
        }
        (hostname.len() > MAX_COMPUTER_NAME).then(|| {
            format!(
                "a computer in a domain has a name of {MAX_COMPUTER_NAME} \
                 letters at most: '{hostname}' is longer"
            )
        })
    }

    /// The `adcli` command joining it as `hostname`, run inside the new
    /// system, with the password on its standard input. The host name is
    /// spelled out, as the live system has another.
    #[must_use]
    pub fn join_command(&self, hostname: &str) -> String {
        let domain = self.name.to_lowercase();
        let computer = hostname.to_uppercase();
        let fqdn = format!("{}.{domain}", hostname.to_lowercase());
        let mut args = vec![
            "join",
            "--domain",
            &domain,
            "--login-user",
            &self.user,
            "--stdin-password",
            "--computer-name",
            &computer,
            "--host-fqdn",
            &fqdn,
        ];
        if let Some(ou) = &self.computer_ou {
            args.extend(["--domain-ou", ou]);
        }
        command_line("adcli", &args)
    }

    /// SSSD's configuration, as realmd writes it.
    #[must_use]
    pub fn sssd_conf(&self) -> String {
        let domain = self.name.to_lowercase();
        let realm = domain.to_uppercase();
        format!(
            r"# Written by zoios-installer, as realmd writes it.
[sssd]
domains = {domain}
services = nss, pam

[domain/{domain}]
ad_domain = {domain}
krb5_realm = {realm}
realmd_tags = manages-system joined-with-adcli
cache_credentials = True
id_provider = ad
access_provider = ad
krb5_store_password_if_offline = True
default_shell = /bin/bash
ldap_id_mapping = True
use_fully_qualified_names = True
fallback_homedir = /home/%u@%d
"
        )
    }
}

/// Joins the configuration's domain from inside the new system under
/// `target`. A domain that cannot be joined does not stop the installation:
/// it is told, and can be joined later.
///
/// # Errors
///
/// Returns an error if SSSD's configuration cannot be written.
pub fn join(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    zoi: &str,
    target: &Path
) -> Result<()> {
    let Some(domain) = &config.domain else {
        return Ok(());
    };
    runner.stage(&format!("Joining the domain {}", domain.name));
    let target_str = target.to_string_lossy();
    let chroot = ["system", "distro", "chroot", &target_str, "--run"];
    let join = domain.join_command(&config.hostname);
    let password = credentials.domain_password.as_deref().unwrap_or_default();
    if let Err(e) = runner.run_with_secret(
        zoi,
        &[chroot.as_slice(), &[&join]].concat(),
        password
    ) {
        runner.note(&format!(
            "the computer is NOT in the domain: {e:#}. Join it later with: \
             sudo realm join --user={} {}",
            domain.user, domain.name
        ));
        return Ok(());
    }
    runner.write(
        &target.join("etc/sssd/sssd.conf"),
        &domain.sssd_conf(),
        0o600
    )?;
    let enable = format!("--root={target_str}");
    let mut steps =
        vec![runner.run("systemctl", &[&enable, "enable", "sssd.service"])];
    if let Some(command) = &distro.domain_logins {
        steps.push(runner.run(zoi, &[chroot.as_slice(), &[command]].concat()));
    }
    for error in steps.into_iter().filter_map(Result::err) {
        runner
            .note(&format!("the domain's users cannot log in yet: {error:#}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A domain.
    fn domain() -> Domain {
        Domain {
            name: "AD.example.org".to_string(),
            user: "Administrator".to_string(),
            computer_ou: None
        }
    }

    #[test]
    fn a_domain_needs_its_full_name_and_a_short_host_name() {
        assert_eq!(domain().problem("desk-1"), None);
        assert!(domain().problem("a-very-long-host-name").is_some());
        for name in ["example", "", "ad..org", "ad.example.org;x", "-a.b"] {
            let wrong = Domain {
                name: name.to_string(),
                ..domain()
            };
            assert!(wrong.problem("desk-1").is_some(), "{name}");
        }
        let nobody = Domain {
            user: "--help".to_string(),
            ..domain()
        };
        assert!(nobody.problem("desk-1").is_some());
    }

    #[test]
    fn the_command_names_this_computer_and_quotes_what_it_is_given() {
        let mut domain = domain();
        domain.computer_ou = Some("OU=New PCs,DC=ad".to_string());
        assert_eq!(
            domain.join_command("Desk-1"),
            "adcli join --domain ad.example.org --login-user Administrator \
             --stdin-password --computer-name DESK-1 --host-fqdn \
             desk-1.ad.example.org --domain-ou 'OU=New PCs,DC=ad'"
        );
        let conf = domain.sssd_conf();
        assert!(conf.contains("\nkrb5_realm = AD.EXAMPLE.ORG\n"), "{conf}");
        assert!(conf.contains("\n[domain/ad.example.org]\n"), "{conf}");
    }
}

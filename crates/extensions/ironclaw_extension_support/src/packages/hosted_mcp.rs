//! Connectors that are a vendor's own hosted MCP server and nothing else: one
//! `manifest.toml` each, with the tools discovered from the server once a
//! person has signed in. A row here embeds `packages/<id>/manifest.toml`; the
//! person-facing words are the same for all of them but for the name.

use std::borrow::Cow;

use ironclaw_host_api::capability::EffectKind;

use super::{PackageBundle, PackageEntry, PackageOnboarding, bytes_asset};

fn bundle(id: &'static str, display_name: &'static str, manifest: &'static str) -> PackageBundle {
    PackageBundle {
        id,
        display_name,
        manifest_toml: Cow::Borrowed(manifest),
        assets: vec![bytes_asset("manifest.toml", manifest.as_bytes())],
        onboarding: Some(PackageOnboarding {
            instructions: format!("Sign in to {display_name} to use its tools."),
            credential_instructions: Some(format!(
                "Sign in to {display_name} in your browser and allow access for ZLO."
            )),
            setup_url: None,
            credential_next_step: format!(
                "{display_name}'s tools are ready as soon as you have signed in."
            ),
        }),
        // The hosted-MCP grant: the server's tools may write on the person's
        // behalf, over the network, with the person's own token.
        trust_effects: Some(vec![
            EffectKind::DispatchCapability,
            EffectKind::Network,
            EffectKind::UseSecret,
            EffectKind::ExternalWrite,
        ]),
    }
}

macro_rules! hosted_connectors {
    ($($id:literal => $name:literal,)+) => {
        pub(super) const PACKAGES: &[PackageEntry] = &[$((
            $id,
            || bundle(
                $id,
                $name,
                include_str!(concat!("../../../packages/", $id, "/manifest.toml")),
            ),
        ),)+];
    };
}

hosted_connectors! {
    "airtable" => "Airtable",
    "amplitude" => "Amplitude",
    "apollo" => "Apollo",
    "asana" => "Asana",
    "atlassian" => "Jira and Confluence",
    "attio" => "Attio",
    "bitly" => "Bitly",
    "box" => "Box",
    "buildkite" => "Buildkite",
    "cal-com" => "Cal.com",
    "calendly" => "Calendly",
    "canva" => "Canva",
    "clay" => "Clay",
    "clerk" => "Clerk",
    "clickup" => "ClickUp",
    "close-crm" => "Close",
    "cloudflare" => "Cloudflare",
    "cloudinary" => "Cloudinary",
    "coda" => "Coda",
    "contentful" => "Contentful",
    "context7" => "Context7",
    "craft-docs" => "Craft",
    "customer-io" => "Customer.io",
    "datadog" => "Datadog",
    "evernote" => "Evernote",
    "exa" => "Exa",
    "fathom" => "Fathom",
    "fireflies" => "Fireflies",
    "gitlab" => "GitLab",
    "grafana" => "Grafana Cloud",
    "granola" => "Granola",
    "guru" => "Guru",
    "hex" => "Hex",
    "hubspot" => "HubSpot",
    "huggingface" => "Hugging Face",
    "incident-io" => "incident.io",
    "intercom" => "Intercom",
    "jam-dev" => "Jam",
    "jotform" => "Jotform",
    "klaviyo" => "Klaviyo",
    "lemlist" => "lemlist",
    "linear" => "Linear",
    "lucid" => "Lucid",
    "make-com" => "Make",
    "mem-ai" => "Mem",
    "mercury" => "Mercury",
    "miro" => "Miro",
    "mixpanel" => "Mixpanel",
    "monday" => "monday.com",
    "neon" => "Neon",
    "netlify" => "Netlify",
    "otter" => "Otter",
    "paypal" => "PayPal",
    "posthog" => "PostHog",
    "prisma" => "Prisma",
    "railway" => "Railway",
    "ramp" => "Ramp",
    "read-ai" => "Read AI",
    "readwise" => "Readwise",
    "resend" => "Resend",
    "sanity" => "Sanity",
    "semrush" => "Semrush",
    "sentry" => "Sentry",
    "shortcut-app" => "Shortcut",
    "square" => "Square",
    "stripe" => "Stripe",
    "supabase" => "Supabase",
    "superhuman" => "Superhuman Mail",
    "tally" => "Tally",
    "todoist" => "Todoist",
    "typeform" => "Typeform",
    "vercel" => "Vercel",
    "webflow" => "Webflow",
    "wix" => "Wix",
    "wordpress" => "WordPress.com",
    "zapier" => "Zapier",
}

/**
 * Single source of truth for "which Hub is this" (decentralization phase 3).
 * Runtime code must not hard-code the jkamma-operated origin; read it here.
 */
export const JKAMMA_HUB_ORIGIN = "https://hub.jkamma.com";
export const JKAMMA_STAGING_HUB_ORIGIN = "https://jkamma-hub-staging.jkamma-hub.workers.dev";
export const DEFAULT_INSTANCE_ORIGIN = "http://127.0.0.1:3020";

/** This Hub's own public origin (HUB_PUBLIC_ORIGIN). Unset or invalid falls back to loopback, never to jkamma. */
export function getInstanceOrigin(env: Record<string, string | undefined> = process.env): string {
  const configured = env.HUB_PUBLIC_ORIGIN?.trim();
  if (configured) {
    try {
      return new URL(configured).origin;
    } catch {
      // fall through
    }
  }
  return DEFAULT_INSTANCE_ORIGIN;
}

export function getInstanceHost(env: Record<string, string | undefined> = process.env): string {
  return new URL(getInstanceOrigin(env)).host;
}

/**
 * True only for the jkamma-operated Hub (production or staging), or when an operator explicitly sets
 * HUB_JKAMMA_SERVICES=1. A self-hosted Hub is a separate operator and gets no Account, Music, Vault,
 * Mail, AI, Commerce or Identity integration, so it fails closed here.
 */
export function isJkammaServicesEnabled(env: Record<string, string | undefined> = process.env): boolean {
  const flag = env.HUB_JKAMMA_SERVICES?.trim().toLowerCase();
  if (flag === "1" || flag === "true") return true;
  if (flag === "0" || flag === "false") return false;
  const origin = getInstanceOrigin(env);
  return origin === JKAMMA_HUB_ORIGIN || origin === JKAMMA_STAGING_HUB_ORIGIN;
}

/**
 * Where the corresponding source of this Hub can be read (AGPL-3.0, HUB_SOURCE_URL). Only an
 * http(s) URL is accepted; unset or invalid returns null and the UI shows nothing.
 */
export function getSourceCodeUrl(env: Record<string, string | undefined> = process.env): string | null {
  const configured = env.HUB_SOURCE_URL?.trim();
  if (!configured) return null;
  try {
    const url = new URL(configured);
    return url.protocol === "https:" || url.protocol === "http:" ? url.href : null;
  } catch {
    return null;
  }
}

/**
 * Product/site name of this Hub (HUB_INSTANCE_NAME, trimmed, at most 80 characters). When unset, the
 * jkamma-operated Hub keeps its current name (`jkammaName`) and every other Hub is simply "Hub".
 */
export function getInstanceName(
  env: Record<string, string | undefined> = process.env,
  jkammaName = "Hub",
): string {
  const configured = env.HUB_INSTANCE_NAME?.trim().replace(/\s+/g, " ").slice(0, 80);
  if (configured) return configured;
  return isJkammaServicesEnabled(env) ? jkammaName : "Hub";
}

export const JKAMMA_PERSONAL_SITE_URL = "https://jkamma.com";
export const JKAMMA_CONTACT_URL = "https://jkamma.com/#contact";

/** The operator's personal-site link is a jkamma-only entry point; a self-hosted Hub shows none. */
export function getPersonalSiteUrl(env: Record<string, string | undefined> = process.env): string | null {
  return isJkammaServicesEnabled(env) ? JKAMMA_PERSONAL_SITE_URL : null;
}

/**
 * Link target for "contact the operator" (HUB_ADMIN_CONTACT: an email address or an http(s) URL).
 * When unset, only the jkamma-operated Hub falls back to its own contact page; every other Hub gets
 * null and the UI shows no link.
 */
export function getAdminContactHref(env: Record<string, string | undefined> = process.env): string | null {
  const configured = env.HUB_ADMIN_CONTACT?.trim().slice(0, 200);
  if (configured) {
    if (/^[^\s@<>"']+@[^\s@<>"']+\.[^\s@<>"']+$/.test(configured)) return `mailto:${configured}`;
    try {
      const url = new URL(configured);
      if (url.protocol === "https:" || url.protocol === "http:") return url.href;
    } catch {
      // fall through
    }
    return null;
  }
  return isJkammaServicesEnabled(env) ? JKAMMA_CONTACT_URL : null;
}

/**
 * Origin of a component the operator runs for this Hub (file component, Commerce). https, or http only on
 * loopback for development. A jkamma host is accepted only on the jkamma-operated Hub: a self-hosted Hub
 * never shares jkamma's file component, Commerce or settlement.
 */
export function parseOwnComponentOrigin(
  value: string | undefined,
  env: Record<string, string | undefined> = process.env,
): string | null {
  const configured = value?.trim();
  if (!configured) return null;
  let url: URL;
  try {
    url = new URL(configured);
  } catch {
    return null;
  }
  if (url.username || url.password || (url.pathname !== "/" && url.pathname !== "") || url.search || url.hash) return null;
  const loopback = url.hostname === "localhost" || url.hostname === "127.0.0.1" || url.hostname === "[::1]";
  if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) return null;
  if (isJkammaHostname(url.hostname) && !isJkammaServicesEnabled(env)) return null;
  return url.origin;
}

/** jkamma-operated hostnames, compared after lower-casing and stripping trailing dots (a trailing-dot spelling is the same host). */
export function isJkammaHostname(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/\.+$/, "");
  return host === "jkamma.com" || host.endsWith(".jkamma.com")
    || host === "jkamma-hub.workers.dev" || host.endsWith(".jkamma-hub.workers.dev");
}
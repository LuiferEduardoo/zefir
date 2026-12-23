//! The template files compiled into the binary. A test checks that every
//! `catalog/*.toml` and `catalog/logos/*.svg` file is listed here.

/// `(id, TOML source)` of every embedded template.
pub(super) const FILES: &[(&str, &str)] = &[
    (
        "activepieces",
        include_str!("../../catalog/activepieces.toml"),
    ),
    ("adminer", include_str!("../../catalog/adminer.toml")),
    ("baserow", include_str!("../../catalog/baserow.toml")),
    ("clickhouse", include_str!("../../catalog/clickhouse.toml")),
    ("directus", include_str!("../../catalog/directus.toml")),
    ("docmost", include_str!("../../catalog/docmost.toml")),
    ("forgejo", include_str!("../../catalog/forgejo.toml")),
    ("ghost", include_str!("../../catalog/ghost.toml")),
    ("gitea", include_str!("../../catalog/gitea.toml")),
    ("gotify", include_str!("../../catalog/gotify.toml")),
    ("grafana", include_str!("../../catalog/grafana.toml")),
    ("it-tools", include_str!("../../catalog/it-tools.toml")),
    ("keycloak", include_str!("../../catalog/keycloak.toml")),
    ("linkding", include_str!("../../catalog/linkding.toml")),
    ("listmonk", include_str!("../../catalog/listmonk.toml")),
    ("mariadb", include_str!("../../catalog/mariadb.toml")),
    ("mattermost", include_str!("../../catalog/mattermost.toml")),
    (
        "meilisearch",
        include_str!("../../catalog/meilisearch.toml"),
    ),
    ("memos", include_str!("../../catalog/memos.toml")),
    ("metabase", include_str!("../../catalog/metabase.toml")),
    ("mongodb", include_str!("../../catalog/mongodb.toml")),
    ("mysql", include_str!("../../catalog/mysql.toml")),
    ("n8n", include_str!("../../catalog/n8n.toml")),
    ("nextcloud", include_str!("../../catalog/nextcloud.toml")),
    ("nocodb", include_str!("../../catalog/nocodb.toml")),
    ("ntfy", include_str!("../../catalog/ntfy.toml")),
    ("ollama", include_str!("../../catalog/ollama.toml")),
    ("open-webui", include_str!("../../catalog/open-webui.toml")),
    ("pgadmin", include_str!("../../catalog/pgadmin.toml")),
    ("plausible", include_str!("../../catalog/plausible.toml")),
    ("postgresql", include_str!("../../catalog/postgresql.toml")),
    ("prometheus", include_str!("../../catalog/prometheus.toml")),
    ("rabbitmq", include_str!("../../catalog/rabbitmq.toml")),
    ("redis", include_str!("../../catalog/redis.toml")),
    ("searxng", include_str!("../../catalog/searxng.toml")),
    (
        "stirling-pdf",
        include_str!("../../catalog/stirling-pdf.toml"),
    ),
    ("typesense", include_str!("../../catalog/typesense.toml")),
    (
        "uptime-kuma",
        include_str!("../../catalog/uptime-kuma.toml"),
    ),
    ("valkey", include_str!("../../catalog/valkey.toml")),
    (
        "vaultwarden",
        include_str!("../../catalog/vaultwarden.toml"),
    ),
    ("wikijs", include_str!("../../catalog/wikijs.toml")),
    ("wordpress", include_str!("../../catalog/wordpress.toml")),
];

/// `(file name, SVG source)` of every embedded template logo.
pub(super) const LOGOS: &[(&str, &str)] = &[
    (
        "activepieces.svg",
        include_str!("../../catalog/logos/activepieces.svg"),
    ),
    (
        "adminer.svg",
        include_str!("../../catalog/logos/adminer.svg"),
    ),
    (
        "baserow.svg",
        include_str!("../../catalog/logos/baserow.svg"),
    ),
    (
        "clickhouse.svg",
        include_str!("../../catalog/logos/clickhouse.svg"),
    ),
    (
        "directus.svg",
        include_str!("../../catalog/logos/directus.svg"),
    ),
    (
        "docmost.svg",
        include_str!("../../catalog/logos/docmost.svg"),
    ),
    (
        "forgejo.svg",
        include_str!("../../catalog/logos/forgejo.svg"),
    ),
    ("ghost.svg", include_str!("../../catalog/logos/ghost.svg")),
    ("gitea.svg", include_str!("../../catalog/logos/gitea.svg")),
    ("gotify.svg", include_str!("../../catalog/logos/gotify.svg")),
    (
        "grafana.svg",
        include_str!("../../catalog/logos/grafana.svg"),
    ),
    (
        "it-tools.svg",
        include_str!("../../catalog/logos/it-tools.svg"),
    ),
    (
        "keycloak.svg",
        include_str!("../../catalog/logos/keycloak.svg"),
    ),
    (
        "linkding.svg",
        include_str!("../../catalog/logos/linkding.svg"),
    ),
    (
        "listmonk.svg",
        include_str!("../../catalog/logos/listmonk.svg"),
    ),
    (
        "mariadb.svg",
        include_str!("../../catalog/logos/mariadb.svg"),
    ),
    (
        "mattermost.svg",
        include_str!("../../catalog/logos/mattermost.svg"),
    ),
    (
        "meilisearch.svg",
        include_str!("../../catalog/logos/meilisearch.svg"),
    ),
    ("memos.svg", include_str!("../../catalog/logos/memos.svg")),
    (
        "metabase.svg",
        include_str!("../../catalog/logos/metabase.svg"),
    ),
    (
        "mongodb.svg",
        include_str!("../../catalog/logos/mongodb.svg"),
    ),
    ("mysql.svg", include_str!("../../catalog/logos/mysql.svg")),
    ("n8n.svg", include_str!("../../catalog/logos/n8n.svg")),
    (
        "nextcloud.svg",
        include_str!("../../catalog/logos/nextcloud.svg"),
    ),
    ("nocodb.svg", include_str!("../../catalog/logos/nocodb.svg")),
    ("ntfy.svg", include_str!("../../catalog/logos/ntfy.svg")),
    ("ollama.svg", include_str!("../../catalog/logos/ollama.svg")),
    (
        "open-webui.svg",
        include_str!("../../catalog/logos/open-webui.svg"),
    ),
    (
        "pgadmin.svg",
        include_str!("../../catalog/logos/pgadmin.svg"),
    ),
    (
        "plausible.svg",
        include_str!("../../catalog/logos/plausible.svg"),
    ),
    (
        "postgresql.svg",
        include_str!("../../catalog/logos/postgresql.svg"),
    ),
    (
        "prometheus.svg",
        include_str!("../../catalog/logos/prometheus.svg"),
    ),
    (
        "rabbitmq.svg",
        include_str!("../../catalog/logos/rabbitmq.svg"),
    ),
    ("redis.svg", include_str!("../../catalog/logos/redis.svg")),
    (
        "searxng.svg",
        include_str!("../../catalog/logos/searxng.svg"),
    ),
    (
        "stirling-pdf.svg",
        include_str!("../../catalog/logos/stirling-pdf.svg"),
    ),
    (
        "typesense.svg",
        include_str!("../../catalog/logos/typesense.svg"),
    ),
    (
        "uptime-kuma.svg",
        include_str!("../../catalog/logos/uptime-kuma.svg"),
    ),
    ("valkey.svg", include_str!("../../catalog/logos/valkey.svg")),
    (
        "vaultwarden.svg",
        include_str!("../../catalog/logos/vaultwarden.svg"),
    ),
    ("wikijs.svg", include_str!("../../catalog/logos/wikijs.svg")),
    (
        "wordpress.svg",
        include_str!("../../catalog/logos/wordpress.svg"),
    ),
];

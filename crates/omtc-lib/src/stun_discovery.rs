use std::net::SocketAddr;
use std::time::Duration;

use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::{Name, RData};

const RECORD_PREFIX: &str = "omt-stun-v1=";
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

fn parse_addresses(records: impl IntoIterator<Item = String>) -> Result<SocketAddr, String> {
    let mut address = None;
    for record in records {
        let record = record.trim();
        let candidate = match record.strip_prefix(RECORD_PREFIX) {
            Some(value) => value.parse().map_err(|_| "invalid STUN TXT address")?,
            None => match record.parse::<SocketAddr>() {
                Ok(value) => value,
                Err(_) => continue,
            },
        };
        let ip = candidate.ip().to_canonical();
        if candidate.port() == 0 || ip.is_unspecified() || ip.is_multicast() {
            return Err("invalid STUN TXT address".into());
        }
        if address.is_some_and(|previous| previous != candidate) {
            return Err("conflicting STUN TXT addresses".into());
        }
        address = Some(candidate);
    }
    address.ok_or("no STUN address in the TXT response".into())
}

pub async fn resolve(domain: &str) -> Result<SocketAddr, String> {
    let name = Name::from_ascii(format!("{}.", domain.trim().trim_end_matches('.')))
        .map_err(|error| error.to_string())?;
    if name.is_root() {
        return Err("missing STUN discovery domain".into());
    }
    let resolver = TokioResolver::builder_tokio()
        .map_err(|error| error.to_string())?
        .build()
        .map_err(|error| error.to_string())?;
    query_stun_address(&resolver, name).await
}

async fn query_stun_address(resolver: &TokioResolver, name: Name) -> Result<SocketAddr, String> {
    let lookup = tokio::time::timeout(LOOKUP_TIMEOUT, resolver.txt_lookup(name))
        .await
        .map_err(|_| "STUN TXT lookup timed out")?
        .map_err(|error| error.to_string())?;
    let records = lookup.answers().iter().filter_map(|record| {
        let RData::TXT(record) = &record.data else {
            return None;
        };
        let bytes: Vec<_> = record
            .txt_data
            .iter()
            .flat_map(|chunk| chunk.iter().copied())
            .collect();
        String::from_utf8(bytes).ok()
    });
    parse_addresses(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn looks_up_and_joins_txt_strings_from_a_dns_server() {
        use hickory_resolver::config::{ConnectionConfig, NameServerConfig, ResolverConfig};
        use hickory_resolver::net::runtime::TokioRuntimeProvider;
        use hickory_resolver::proto::op::{Message, MessageType};
        use hickory_resolver::proto::rr::{Record, RecordType, rdata::TXT};

        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = socket.local_addr().unwrap();
        let mut connection = ConnectionConfig::udp();
        connection.port = server.port();
        let config = ResolverConfig::from_name_servers(vec![NameServerConfig::new(
            server.ip(),
            true,
            vec![connection],
        )]);
        let responder = tokio::spawn(async move {
            let mut bytes = [0; 2048];
            let (len, client) = socket.recv_from(&mut bytes).await.unwrap();
            let query = Message::from_vec(&bytes[..len]).unwrap();
            let question = query.queries[0].clone();
            assert_eq!(question.query_type(), RecordType::TXT);
            let record = Record::from_rdata(
                question.name().clone(),
                60,
                RData::TXT(
                    TXT::try_new([&b"omt-stun-v1="[..], &b"192.0.2.42:3478"[..]].into_iter())
                        .unwrap(),
                ),
            );
            let mut reply = Message::new(query.id, MessageType::Response, query.op_code);
            reply.add_query(question).add_answer(record);
            socket
                .send_to(&reply.to_vec().unwrap(), client)
                .await
                .unwrap();
        });
        let resolver = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            .build()
            .unwrap();
        let name = Name::from_ascii("stun-config.example.test.").unwrap();
        let address = query_stun_address(&resolver, name).await.unwrap();
        assert_eq!(address, "192.0.2.42:3478".parse().unwrap());
        responder.await.unwrap();
    }

    #[test]
    fn selects_one_stun_endpoint_among_other_txt_records() {
        let records = [
            "v=spf1 -all",
            "omt-stun-v1=[2001:db8::1]:3478",
            "[2001:db8::1]:3478",
        ];
        assert_eq!(
            parse_addresses(records.map(str::to_string)).unwrap(),
            "[2001:db8::1]:3478".parse().unwrap()
        );
    }

    #[test]
    fn rejects_ambiguous_or_unusable_stun_endpoints() {
        for records in [
            vec!["192.0.2.1:3478", "192.0.2.2:3478"],
            vec!["omt-stun-v1=192.0.2.1:0"],
            vec!["omt-stun-v1=[::ffff:0.0.0.0]:3478"],
            vec!["omt-stun-v1=[::ffff:224.0.0.1]:3478"],
            vec!["omt-stun-v1=stun.example.com:3478"],
            vec!["v=spf1 -all"],
        ] {
            assert!(parse_addresses(records.into_iter().map(str::to_string)).is_err());
        }
    }
}

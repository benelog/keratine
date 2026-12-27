//! RFC 8448's simple 1-RTT trace (section 3), replayed against the client, and hand-made servers for the cases that
//! the trace doesn't cover.
//!
//! The trace's values are copied from the RFC's text as hexadecimal, each with the step and the label that the RFC
//! gives it. Its server certificate is a self-signed RSA certificate for "rsa", valid from 2016 to 2026; the
//! replay trusts it as its own anchor, at a time in 2018, without a host name. Its key has 1024 bits, which
//! kera_webpki_algs refuses, as ring does, so the replay checks RSA with `SmallRsa` below.

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

use kera_rsa::SignatureHash;
use pki_types::pem::PemObject;
use pki_types::{AlgorithmIdentifier, CertificateDer, InvalidSignature, SignatureVerificationAlgorithm};
use webpki::{EndEntityCert, Error as CertificateError};

use crate::cipher::Protection;
use crate::codec::Reader;
use crate::config::{keratine_for_scheme, Algorithms};
use crate::error::*;
use crate::handshake::{read_encrypted_extensions, verify_certificate_verify, ClientSecrets};
use crate::schedule::{expand_label, finished_data, hkdf_label, Hash, Schedule};
use crate::stream::connect_with;
use crate::*;

// client: create an ephemeral x25519 key pair: private key
const CLIENT_PRIVATE_KEY: &str = "49af42ba7f7994852d713ef2784bcbcaa7911de26adc5642cb634540e7ea5005";

// client: create an ephemeral x25519 key pair: public key
const CLIENT_PUBLIC_KEY: &str = "99381de560e4bd43d23d8e435a7dbafeb3c06e51c13cae4d5413691e529aaf2c";

// client: construct a ClientHello handshake message: ClientHello
const CLIENT_HELLO: &str = "\
    010000c00303cb34ecb1e78163ba1c38c6dacb196a6dffa21a8d9912ec18a2ef6283024dece700000613011303130201\
    0000910000000b0009000006736572766572ff01000100000a00140012001d0017001800190100010101020103010400\
    230000003300260024001d002099381de560e4bd43d23d8e435a7dbafeb3c06e51c13cae4d5413691e529aaf2c002b00\
    03020304000d0020001e040305030603020308040805080604010501060102010402050206020202002d00020101001c\
    00024001";

// client: send handshake record: complete record
const CLIENT_HELLO_RECORD: &str = "\
    16030100c4010000c00303cb34ecb1e78163ba1c38c6dacb196a6dffa21a8d9912ec18a2ef6283024dece70000061301\
    13031302010000910000000b0009000006736572766572ff01000100000a00140012001d001700180019010001010102\
    0103010400230000003300260024001d002099381de560e4bd43d23d8e435a7dbafeb3c06e51c13cae4d5413691e529a\
    af2c002b0003020304000d0020001e040305030603020308040805080604010501060102010402050206020202002d00\
    020101001c00024001";

// server: extract secret "early": secret
const EARLY_SECRET: &str = "33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a";

// server: create an ephemeral x25519 key pair: public key
const SERVER_PUBLIC_KEY: &str = "c9828876112095fe66762bdbf7c672e156d6cc253b833df1dd69b1b04e751f0f";

// server: construct a ServerHello handshake message: ServerHello
const SERVER_HELLO: &str = "\
    020000560303a6af06a4121860dc5e6e60249cd34c95930c8ac5cb1434dac155772ed3e2692800130100002e00330024\
    001d0020c9828876112095fe66762bdbf7c672e156d6cc253b833df1dd69b1b04e751f0f002b00020304";

// server: derive secret for handshake "tls13 derived": expanded
const DERIVED_FOR_HANDSHAKE: &str = "6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba";

// server: extract secret "handshake": IKM
const SHARED_SECRET: &str = "8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d";

// server: extract secret "handshake": secret
const HANDSHAKE_SECRET: &str = "1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac";

// server: derive secret "tls13 c hs traffic": expanded
const CLIENT_HANDSHAKE_SECRET: &str = "b3eddb126e067f35a780b3abf45e2d8f3b1a950738f52e9600746a0e27a55a21";

// server: derive secret "tls13 s hs traffic": expanded
const SERVER_HANDSHAKE_SECRET: &str = "b67b7d690cc16c4e75e54213cb2d37b4e9c912bcded9105d42befd59d391ad38";

// server: extract secret "master": secret
const MASTER_SECRET: &str = "18df06843d13a08bf2a449844c5f8a478001bc4d4c627984d5a41da8d0402919";

// server: send handshake record: complete record
const SERVER_HELLO_RECORD: &str = "\
    160303005a020000560303a6af06a4121860dc5e6e60249cd34c95930c8ac5cb1434dac155772ed3e269280013010000\
    2e00330024001d0020c9828876112095fe66762bdbf7c672e156d6cc253b833df1dd69b1b04e751f0f002b00020304";

// server: derive write traffic keys for handshake data: key expanded
const SERVER_HANDSHAKE_KEY: &str = "3fce516009c21727d0f2e4e86ee403bc";

// server: derive write traffic keys for handshake data: iv expanded
const SERVER_HANDSHAKE_IV: &str = "5d313eb2671276ee13000b30";

// server: calculate finished "tls13 finished": finished
const SERVER_FINISHED_VERIFY_DATA: &str = "9b9b141d906337fbd2cbdce71df4deda4ab42c309572cb7fffee5454b78f0718";

// server: send handshake record: payload
const SERVER_FLIGHT: &str = "\
    080000240022000a00140012001d00170018001901000101010201030104001c00024001000000000b0001b9000001b5\
    0001b0308201ac30820115a003020102020102300d06092a864886f70d01010b0500300e310c300a0603550403130372\
    7361301e170d3136303733303031323335395a170d3236303733303031323335395a300e310c300a0603550403130372\
    736130819f300d06092a864886f70d010101050003818d0030818902818100b4bb498f8279303d980836399b36c6988c\
    0c68de55e1bdb826d3901a2461eafd2de49a91d015abbc9a95137ace6c1af19eaa6af98c7ced43120998e187a80ee0cc\
    b0524b1b018c3e0b63264d449a6d38e22a5fda430846748030530ef0461c8ca9d9efbfae8ea6d1d03e2bd193eff0ab9a\
    8002c47428a6d35a8d88d79f7f1e3f0203010001a31a301830090603551d1304023000300b0603551d0f0404030205a0\
    300d06092a864886f70d01010b05000381810085aad2a0e5b9276b908c65f73a7267170618a54c5f8a7b337d2df7a594\
    365417f2eae8f8a58c8f8172f9319cf36b7fd6c55b80f21a03015156726096fd335e5e67f2dbf102702e608ccae6bec1\
    fc63a42a99be5c3eb7107c3c54e9b9eb2bd5203b1c3b84e0a8b2f759409ba3eac9d91d402dcc0cc8f8961229ac9187b4\
    2b4de100000f000084080400805a747c5d88fa9bd2e55ab085a61015b7211f824cd484145ab3ff52f1fda8477b0b7abc\
    90db78e2d33a5c141a078653fa6bef780c5ea248eeaaa785c4f394cab6d30bbe8d4859ee511f602957b15411ac027671\
    459e46445c9ea58c181e818e95b8c3fb0bf3278409d3be152a3da5043e063dda65cdf5aea20d53dfacd42f74f3140000\
    209b9b141d906337fbd2cbdce71df4deda4ab42c309572cb7fffee5454b78f0718";

// server: send handshake record: complete record
const SERVER_FLIGHT_RECORD: &str = "\
    17030302a2d1ff334a56f5bff6594a07cc87b580233f500f45e489e7f33af35edf7869fcf40aa40aa2b8ea73f848a7ca\
    07612ef9f945cb960b4068905123ea78b111b429ba9191cd05d2a389280f526134aadc7fc78c4b729df828b5ecf7b13b\
    d9aefb0e57f271585b8ea9bb355c7c79020716cfb9b1183ef3ab20e37d57a6b9d7477609aee6e122a4cf51427325250c\
    7d0e509289444c9b3a648f1d71035d2ed65b0e3cdd0cbae8bf2d0b227812cbb360987255cc744110c453baa4fcd61092\
    8d809810e4b7ed1a8fd991f06aa6248204797e36a6a73b70a2559c09ead686945ba246ab66e5edd8044b4c6de3fcf2a8\
    9441ac66272fd8fb330ef8190579b3684596c960bd596eea520a56a8d650f563aad27409960dca63d3e688611ea5e22f\
    4415cf9538d51a200c27034272968a264ed6540c84838d89f72c24461aad6d26f59ecaba9acbbb317b66d902f4f292a3\
    6ac1b639c637ce343117b659622245317b49eeda0c6258f100d7d961ffb138647e92ea330faeea6dfa31c7a84dc3bd7e\
    1b7a6c7178af36879018e3f252107f243d243dc7339d5684c8b0378bf30244da8c87c843f5e56eb4c5e8280a2b48052c\
    f93b16499a66db7cca71e4599426f7d461e66f99882bd89fc50800becca62d6c74116dbd2972fda1fa80f85df881edbe\
    5a37668936b335583b599186dc5c6918a396fa48a181d6b6fa4f9d62d513afbb992f2b992f67f8afe67f76913fa388cb\
    5630c8ca01e0c65d11c66a1e2ac4c85977b7c7a6999bbf10dc35ae69f5515614636c0b9b68c19ed2e31c0b3b66763038\
    ebba42f3b38edc0399f3a9f23faa63978c317fc9fa66a73f60f0504de93b5b845e275592c12335ee340bbc4fddd50278\
    4016e4b3be7ef04dda49f4b440a30cb5d2af939828fd4ae3794e44f94df5a631ede42c1719bfdabf0253fe5175be898e\
    750edc53370d2b";

// server: derive secret "tls13 c ap traffic": expanded
const CLIENT_APPLICATION_SECRET: &str = "9e40646ce79a7f9dc05af8889bce6552875afa0b06df0087f792ebb7c17504a5";

// server: derive secret "tls13 s ap traffic": expanded
const SERVER_APPLICATION_SECRET: &str = "a11af9f05531f856ad47116b45a950328204b4f44bfb6b3a4b4f1f3fcb631643";

// server: derive write traffic keys for application data: key expanded
const SERVER_APPLICATION_KEY: &str = "9f02283b6c9c07efc26bb9f2ac92e356";

// server: derive write traffic keys for application data: iv expanded
const SERVER_APPLICATION_IV: &str = "cf782b88dd83549aadf1e984";

// server: derive read traffic keys for handshake data: key expanded
const CLIENT_HANDSHAKE_KEY: &str = "dbfaa693d1762c5b666af5d950258d01";

// server: derive read traffic keys for handshake data: iv expanded
const CLIENT_HANDSHAKE_IV: &str = "5bd3c71b836e0b76bb73265f";

// client: calculate finished "tls13 finished": finished
const CLIENT_FINISHED_VERIFY_DATA: &str = "a8ec436d677634ae525ac1fcebe11a039ec17694fac6e98527b642f2edd5ce61";

// client: send handshake record: complete record
const CLIENT_FINISHED_RECORD: &str = "\
    170303003575ec4dc238cce60b298044a71e219c56cc77b0517fe9b93c7a4bfc44d87f38f80338ac98fc46deb384bd1c\
    aeacab6867d726c40546";

// client: derive write traffic keys for application data: key expanded
const CLIENT_APPLICATION_KEY: &str = "17422dda596ed5d9acd890e3c63f5051";

// client: derive write traffic keys for application data: iv expanded
const CLIENT_APPLICATION_IV: &str = "5b78923dee08579033e523d9";

// server: send handshake record: complete record
const NEW_SESSION_TICKET_RECORD: &str = "\
    17030300de3a6b8f90414a97d6959c3487680de5134a2b240e6cffac116e95d41d6af8f6b580dcf3d11d63c758db289a\
    015940252f55713e061dc13e078891a38efbcf5753ad8ef170ad3c7353d16d9da773b9ca7f2b9fa1b6c0d4a3d03f75e0\
    9c30ba1e62972ac46f75f7b981be63439b2999ce13064615139891d5e4c5b406f16e3fc181a77ca475840025db2f0a77\
    f81b5ab05b94c01346755f69232c86519d86cbeeac87aac347d143f9605d64f650db4d023e70e952ca49fe5137121c74\
    bc2697687e248746d6df353005f3bce18696129c8153556b3b6c6779b37bf15985684f";

// client: send application_data record: payload
const CLIENT_DATA: &str = "\
    000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f\
    3031";

// client: send application_data record: complete record
const CLIENT_DATA_RECORD: &str = "\
    1703030043a23f7054b62c94d0affafe8228ba55cbefacea42f914aa66bcab3f2b9819a8a5b46b395bd54a9a20441e2b\
    62974e1f5a6292a2977014bd1e3deae63aeebb21694915e4";

// server: send application_data record: payload
const SERVER_DATA: &str = "\
    000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f\
    3031";

// server: send application_data record: complete record
const SERVER_DATA_RECORD: &str = "\
    17030300432e937e11ef4ac740e538ad36005fc4a46932fc3225d05f82aa1b36e30efaf97d90e6dffc602dcb501a59a8\
    fcc49c4bf2e5f0a21c0047c2abf332540dd032e167c2955d";

// client: send alert record: complete record
const CLIENT_ALERT_RECORD: &str = "1703030013c9872760655666b74d7ff1153efd6db6d0b0e3";

// server: send alert record: complete record
const SERVER_ALERT_RECORD: &str = "1703030013b58fd67166ebf599d24720cfbe7efa7a8864a9";


// RFC 8448, section 5: the client offers X25519, the server asks by HelloRetryRequest (with a cookie) for P-256.

// client: create an ephemeral x25519 key pair: private key
const RETRY_CLIENT_X25519_KEY: &str = "0ed02f8e8117efc75ca7ac32aa7e34eda64cdc0ddad154a5e85289f959f63204";

// client: construct a ClientHello handshake message: ClientHello
const RETRY_FIRST_HELLO: &str = "\
    010000b00303b0b1c5a5aa37c5919f2ed1d5c6fff7fcb7849716945a2b8cee9258a346677b6f00000613011303130201\
    0000810000000b0009000006736572766572ff01000100000a00080006001d00170018003300260024001d0020e8e8e3\
    f3b93a25ed97a14a7dcacb8a272c6288e585c6484d05262fcad062ad1f002b0003020304000d0020001e040305030603\
    020308040805080604010501060102010402050206020202002d00020101001c00024001";

// client: send handshake record: complete record
const RETRY_FIRST_HELLO_RECORD: &str = "\
    16030100b4010000b00303b0b1c5a5aa37c5919f2ed1d5c6fff7fcb7849716945a2b8cee9258a346677b6f0000061301\
    13031302010000810000000b0009000006736572766572ff01000100000a00080006001d00170018003300260024001d\
    0020e8e8e3f3b93a25ed97a14a7dcacb8a272c6288e585c6484d05262fcad062ad1f002b0003020304000d0020001e04\
    0305030603020308040805080604010501060102010402050206020202002d00020101001c00024001";

// server: send handshake record: complete record
const RETRY_REQUEST_RECORD: &str = "\
    16030300b0020000ac0303cf21ad74e59a6111be1d8c021e65b891c2a211167abb8c5e079e09e2c8a8339c0013010000\
    84003300020017002c0074007271dcd04bb88bc3189119398a00000000eefafc76c146b823b096f8aacad365dd003095\
    3f4edf625636e5f21bb2e23fcc654b1b5b40318d10d137abcbb87574e36e8a1f025f7dfa5d6e50781b5eda4aa15b0c8b\
    e778257d16aa3030e9e7841dd9e4c0342267e8ca0caf571fb2b7cff0f934b0002b00020304";

// client: create an ephemeral P-256 key pair: private key
const RETRY_CLIENT_P256_KEY: &str = "ab5473467e19346ceb0a0414e41da21d4d2445bc3025afe97c4e8dc8d513da39";

// client: construct a ClientHello handshake message: ClientHello
const RETRY_SECOND_HELLO: &str = "\
    010001fc0303b0b1c5a5aa37c5919f2ed1d5c6fff7fcb7849716945a2b8cee9258a346677b6f00000613011303130201\
    0001cd0000000b0009000006736572766572ff01000100000a00080006001d001700180033004700450017004104a6da\
    7392ec591e17abfd535964b99894d13befb221b3def2ebe3830eac8f0151812677c4d6d2237e85cf01d6910cfb83954e\
    76ba7352830534159897e8065780002b0003020304000d0020001e040305030603020308040805080604010501060102\
    010402050206020202002c0074007271dcd04bb88bc3189119398a00000000eefafc76c146b823b096f8aacad365dd00\
    30953f4edf625636e5f21bb2e23fcc654b1b5b40318d10d137abcbb87574e36e8a1f025f7dfa5d6e50781b5eda4aa15b\
    0c8be778257d16aa3030e9e7841dd9e4c0342267e8ca0caf571fb2b7cff0f934b0002d00020101001c00024001001500\
    af0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    0000000000000000000000000000000000000000000000000000000000000000";

// client: send handshake record: complete record
const RETRY_SECOND_HELLO_RECORD: &str = "\
    1603030200010001fc0303b0b1c5a5aa37c5919f2ed1d5c6fff7fcb7849716945a2b8cee9258a346677b6f0000061301\
    13031302010001cd0000000b0009000006736572766572ff01000100000a00080006001d001700180033004700450017\
    004104a6da7392ec591e17abfd535964b99894d13befb221b3def2ebe3830eac8f0151812677c4d6d2237e85cf01d691\
    0cfb83954e76ba7352830534159897e8065780002b0003020304000d0020001e04030503060302030804080508060401\
    0501060102010402050206020202002c0074007271dcd04bb88bc3189119398a00000000eefafc76c146b823b096f8aa\
    cad365dd0030953f4edf625636e5f21bb2e23fcc654b1b5b40318d10d137abcbb87574e36e8a1f025f7dfa5d6e50781b\
    5eda4aa15b0c8be778257d16aa3030e9e7841dd9e4c0342267e8ca0caf571fb2b7cff0f934b0002d00020101001c0002\
    4001001500af000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
    00000000000000000000000000000000000000000000000000000000000000000000000000";

// server: extract secret "handshake": IKM
const RETRY_SHARED_SECRET: &str = "c142ce13ca11b5c2233652e63ad3d97844f1621fbfb9de69d547dc8fedeabeb4";

// server: send handshake record: complete record
const RETRY_SERVER_HELLO_RECORD: &str = "\
    160303007b020000770303bb341d847fd789c47c387172dc0c9bf147fccacb5043d86ca4c598d3ff571b980013010000\
    4f003300450017004104583e054b7a66672ae020ad9d2686fcc85b5ad41a134a0f03ee72b893052bd85b4c8de6776f5b\
    04ac07d83540eab3e3d9c547bc6528c4317d294686093a6cad7d002b00020304";

// server: send handshake record: complete record
const RETRY_SERVER_FLIGHT_RECORD: &str = "\
    170303029699bee20baf5b7fc727bfab6223928a381e6d0cf9c4da653f9d2a7b23f7de11cce842d5cf75631763450ffb\
    8b0cc1d238e658af7a12adc86243114ab14a1da2fae42621ce483fb6242eabfaad52566b02b31d2eddedefeb80e66a99\
    00d5f973b40c4fdf74719ecf1b68d7f9c3b6ceb903ca13dd1bb8f8187ae33417e1d152522c5822a1a03ad52c838c5595\
    3d610222874cce8e1790b229a2aa0b53c8d377ee720182951dc6181dc5d90bd1f0105ed1e84aa5f75957c6661897079e\
    5ea5007449e3197bdc7c9beeedddeafdd844afa5c315ecfe65e576afe909812880620ec7048b42d7f5c78d76f299d6d8\
    2534bdd8f512febc0ed3814aca470cd8000d3e1cb9962b052fbb950df683a52c2ba77ed3713b122937a6e5170964e2ab\
    7969dcd980b3db9b458da7603124d6dc005e4d6e04b4d0c4baf3275db827dbba0a6db09672171fc057b3851d7e026841\
    e2978fbd2346bbefdd0376bb1108fe9acc92189f5650aa5e85d8e8c7b67ac510dba003d3d7e16350bb66d45013efd44c\
    9b607c0d318c4c7d1a1f5cbc57e20611804e3787d7b4a4b5f08ed8fd70bdaeade02260b12ab842ef690b4a3ee7911e84\
    1b374ecd5ebbbc2a54d047b600336dd7d0c88b4bc10e58ee6cb656de7247fa20d8e91deb84628608cf80615b62e96c14\
    91c7ac3755eb6901405d3474fe1ac79d106a0cee56c2577fc88480f96cb6b8c681b7b68b53c146093908f350888175bd\
    fb0b1e31ad61e30ba0adfe6d223aa03c0783b5001a57587c328a9afcfcfb978d1cd4328f7d9d60530e630befd96c0c81\
    6ee20b0100768ae2a6df51fc68f172740a79af11398ee3be1252491fa9c693479e877f94ab7c5f8cad480203e6ab7b87\
    dd71e8a0729113df17f5eee86ce108d1d72007ec1cd13c85a6c149621e77b7d78d805a30f0be030c315e54";

// client: send handshake record: complete record
const RETRY_CLIENT_FINISHED_RECORD: &str = "\
    1703030035d74f1923c662fd34137c6f502f3dd2b93d951d1b3bc97e42afe23c31abea92fe91b474999e85e3b791ce25\
    2fe8c3e9f939a4120cb2";

// client: send alert record: complete record
const RETRY_CLIENT_ALERT_RECORD: &str = "17030300132ea6cdf749196023e2b3a49491695536426047";

// server: send alert record: complete record
const RETRY_SERVER_ALERT_RECORD: &str = "1703030013519fc5075cb0884349759ff9ef6f011bb4c6f2";

const JAN_2018: i64 = 1514764800;

fn from_hex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    while i + 1 < digits.len() {
        bytes.push(nibble(digits[i]) * 16 + nibble(digits[i + 1]));
        i += 2;
    }
    bytes
}

fn nibble(digit: u8) -> u8 {
    if digit <= b'9' { digit - b'0' } else { digit - b'a' + 10 }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    find(haystack, needle).is_some()
}

fn array(text: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&from_hex(text));
    out
}

/// A server that has said everything already: reads come from `input`, and writes are kept in `output`.
struct Script {
    input: Vec<u8>,
    at: usize,
    output: Vec<u8>,
}

impl Script {
    fn new(parts: &[&[u8]]) -> Script {
        let mut input = Vec::new();
        for part in parts {
            input.extend_from_slice(part);
        }
        Script { input, at: 0, output: Vec::new() }
    }
}

impl Read for Script {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = buffer.len().min(self.input.len() - self.at);
        buffer[..count].copy_from_slice(&self.input[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

impl Write for Script {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.output.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The RFC's server certificate, from its Certificate message.
fn rfc_certificate() -> CertificateDer<'static> {
    let flight = from_hex(SERVER_FLIGHT);
    // EncryptedExtensions is 40 bytes; Certificate follows, with an empty context and a three-byte list length.
    let certificate = &flight[40..];
    let mut reader = Reader::new(&certificate[4..]);
    reader.vec8().unwrap();
    let mut list = Reader::new(reader.vec24().unwrap());
    CertificateDer::from(list.vec24().unwrap().to_vec())
}

/// RSA with SHA-256 for keys of 1024 bits or more, which RFC 8448's server has: PKCS #1 v1.5 for its certificate's
/// own signature, and RSASSA-PSS for its CertificateVerify. For the replay only; kera_webpki_algs takes 2048 bits.
#[derive(Debug)]
struct SmallRsa {
    pss: bool,
}

const RSA_ENCRYPTION: &[u8] = &[0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
const RSA_PKCS1_SHA256: &[u8] = &[0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00];
const RSA_PSS_SHA256: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a, 0x30, 0x34, 0xa0, 0x0f, 0x30, 0x0d, 0x06, 0x09, 0x60,
    0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0xa1, 0x1c, 0x30, 0x1a, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86,
    0xf7, 0x0d, 0x01, 0x01, 0x08, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00,
    0xa2, 0x03, 0x02, 0x01, 0x20,
];

impl SignatureVerificationAlgorithm for SmallRsa {
    fn verify_signature(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<(), InvalidSignature> {
        let key = kera_rsa::PublicKey::from_pkcs1_der(public_key).map_err(|_| InvalidSignature)?;
        let result = if self.pss {
            kera_rsa::verify_pss(&key, SignatureHash::Sha256, message, signature)
        } else {
            kera_rsa::verify_pkcs1v15(&key, SignatureHash::Sha256, message, signature)
        };
        result.map_err(|_| InvalidSignature)
    }

    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        AlgorithmIdentifier::from_slice(RSA_ENCRYPTION)
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        AlgorithmIdentifier::from_slice(if self.pss { RSA_PSS_SHA256 } else { RSA_PKCS1_SHA256 })
    }
}

static SMALL_RSA_PKCS1: SmallRsa = SmallRsa { pss: false };
static SMALL_RSA_PSS: SmallRsa = SmallRsa { pss: true };

/// kera_webpki_algs' algorithms, after `SmallRsa`, which webpki then tries first for RSA PKCS #1 with SHA-256.
fn with_small_rsa() -> Vec<&'static dyn SignatureVerificationAlgorithm> {
    let mut all: Vec<&'static dyn SignatureVerificationAlgorithm> = vec![&SMALL_RSA_PKCS1];
    all.extend(kera_webpki_algs::all_verification_algs());
    all
}

fn small_rsa_for_scheme(scheme: u16) -> Option<&'static dyn SignatureVerificationAlgorithm> {
    if scheme == 0x0804 {
        return Some(&SMALL_RSA_PSS);
    }
    keratine_for_scheme(scheme)
}

/// A configuration that takes RFC 8448's 1024-bit RSA key.
fn small_rsa(mut config: TlsConfig) -> TlsConfig {
    config.algorithms = Algorithms { all: with_small_rsa, for_scheme: small_rsa_for_scheme };
    config
}

fn rfc_anchors() -> Arc<TrustAnchors> {
    let mut anchors = TrustAnchors::new();
    anchors.add(&rfc_certificate()).unwrap();
    Arc::new(anchors)
}

fn rfc_config() -> TlsConfig {
    small_rsa(TlsConfig::new("server", rfc_anchors()).verify_host_name(false).time(JAN_2018))
}

fn rfc_secrets() -> ClientSecrets {
    let hello = from_hex(CLIENT_HELLO);
    let mut random = [0u8; 32];
    random.copy_from_slice(&hello[6..38]);
    ClientSecrets {
        random,
        session_id: Vec::new(),
        key_share_secret: array(CLIENT_PRIVATE_KEY),
        p256_secret: array(RETRY_CLIENT_P256_KEY),
        hellos: vec![hello],
    }
}

#[test]
fn hkdf_labels_match_rfc8448() {
    // "derive write traffic keys for handshake data": key info and iv info.
    assert_eq!(hkdf_label(b"key", &[], 16), from_hex("001009746c733133206b657900"));
    assert_eq!(hkdf_label(b"iv", &[], 12), from_hex("000c08746c73313320697600"));
}

#[test]
fn p256_ecdh_matches_rfc8448() {
    let server_share = from_hex(RETRY_SERVER_HELLO_RECORD);
    // The ServerHello's key_share: 0033 0045 0017 0041 and the 65-byte point, at the end before supported_versions.
    let at = find(&server_share, &[0x00, 0x17, 0x00, 0x41]).unwrap();
    let peer = kera_ecc::P256PublicKey::from_sec1(&server_share[at + 4..at + 4 + 65]).unwrap();
    let shared = kera_ecc::p256_shared_secret(&array(RETRY_CLIENT_P256_KEY), &peer).unwrap();
    assert_eq!(shared.to_vec(), from_hex(RETRY_SHARED_SECRET));
}

#[test]
fn x25519_matches_rfc8448() {
    assert_eq!(kera_ecc::x25519_public_key(&array(CLIENT_PRIVATE_KEY)).to_vec(), from_hex(CLIENT_PUBLIC_KEY));
    let shared = kera_ecc::x25519_shared_secret(&array(CLIENT_PRIVATE_KEY), &array(SERVER_PUBLIC_KEY)).unwrap();
    assert_eq!(shared.to_vec(), from_hex(SHARED_SECRET));
}

#[test]
fn key_schedule_matches_rfc8448() {
    let hash = Hash::Sha256;
    assert_eq!(hash.extract(&[], &[0u8; 32]), from_hex(EARLY_SECRET));
    let mut transcript = from_hex(CLIENT_HELLO);
    transcript.extend_from_slice(&from_hex(SERVER_HELLO));
    let schedule = Schedule::handshake(hash, &from_hex(SHARED_SECRET), &hash.digest(&transcript)).unwrap();
    assert_eq!(schedule.handshake_secret.bytes().to_vec(), from_hex(HANDSHAKE_SECRET));
    assert_eq!(schedule.client_handshake.bytes().to_vec(), from_hex(CLIENT_HANDSHAKE_SECRET));
    assert_eq!(schedule.server_handshake.bytes().to_vec(), from_hex(SERVER_HANDSHAKE_SECRET));
    let master = schedule.master().unwrap();
    assert_eq!(master.bytes().to_vec(), from_hex(MASTER_SECRET));

    // The server's Finished covers ClientHello..CertificateVerify; the flight ends with Finished's 36 bytes.
    let flight = from_hex(SERVER_FLIGHT);
    let mut before_finished = transcript.clone();
    before_finished.extend_from_slice(&flight[..flight.len() - 36]);
    let server_finished = finished_data(hash, schedule.server_handshake.bytes(), &hash.digest(&before_finished)).unwrap();
    assert_eq!(server_finished, from_hex(SERVER_FINISHED_VERIFY_DATA));

    transcript.extend_from_slice(&flight);
    let through_finished = hash.digest(&transcript);
    let client_finished = finished_data(hash, schedule.client_handshake.bytes(), &through_finished).unwrap();
    assert_eq!(client_finished, from_hex(CLIENT_FINISHED_VERIFY_DATA));
    let client_application = crate::schedule::derive_secret(hash, master.bytes(), b"c ap traffic", &through_finished).unwrap();
    let server_application = crate::schedule::derive_secret(hash, master.bytes(), b"s ap traffic", &through_finished).unwrap();
    assert_eq!(client_application, from_hex(CLIENT_APPLICATION_SECRET));
    assert_eq!(server_application, from_hex(SERVER_APPLICATION_SECRET));
}

#[test]
fn traffic_keys_match_rfc8448() {
    let hash = Hash::Sha256;
    for (secret, key, iv) in [
        (SERVER_HANDSHAKE_SECRET, SERVER_HANDSHAKE_KEY, SERVER_HANDSHAKE_IV),
        (CLIENT_HANDSHAKE_SECRET, CLIENT_HANDSHAKE_KEY, CLIENT_HANDSHAKE_IV),
        (SERVER_APPLICATION_SECRET, SERVER_APPLICATION_KEY, SERVER_APPLICATION_IV),
        (CLIENT_APPLICATION_SECRET, CLIENT_APPLICATION_KEY, CLIENT_APPLICATION_IV),
    ] {
        assert_eq!(expand_label(hash, &from_hex(secret), b"key", &[], 16).unwrap(), from_hex(key));
        assert_eq!(expand_label(hash, &from_hex(secret), b"iv", &[], 12).unwrap(), from_hex(iv));
    }
}

#[test]
fn record_protection_matches_rfc8448() {
    let suite = CipherSuite::Aes128GcmSha256;
    let record = from_hex(SERVER_FLIGHT_RECORD);
    let mut server = Protection::new(suite, &from_hex(SERVER_HANDSHAKE_SECRET)).unwrap();
    let (content_type, content) = server.open(&record[..5], &record[5..]).unwrap();
    assert_eq!(content_type, 22);
    assert_eq!(content, from_hex(SERVER_FLIGHT));

    let mut client = Protection::new(suite, &from_hex(CLIENT_HANDSHAKE_SECRET)).unwrap();
    let mut finished = vec![20u8, 0, 0, 32];
    finished.extend_from_slice(&from_hex(CLIENT_FINISHED_VERIFY_DATA));
    assert_eq!(client.seal(22, &finished).unwrap(), from_hex(CLIENT_FINISHED_RECORD));

    let mut client = Protection::new(suite, &from_hex(CLIENT_APPLICATION_SECRET)).unwrap();
    assert_eq!(client.seal(23, &from_hex(CLIENT_DATA)).unwrap(), from_hex(CLIENT_DATA_RECORD));
    assert_eq!(client.seal(21, &[1, 0]).unwrap(), from_hex(CLIENT_ALERT_RECORD));

    // The server's NewSessionTicket comes first under its application key, then its data, then its alert.
    let mut server = Protection::new(suite, &from_hex(SERVER_APPLICATION_SECRET)).unwrap();
    let ticket = from_hex(NEW_SESSION_TICKET_RECORD);
    assert_eq!(server.open(&ticket[..5], &ticket[5..]).unwrap().0, 22);
    let data = from_hex(SERVER_DATA_RECORD);
    assert_eq!(server.open(&data[..5], &data[5..]).unwrap(), (23, from_hex(SERVER_DATA)));
    let alert = from_hex(SERVER_ALERT_RECORD);
    assert_eq!(server.open(&alert[..5], &alert[5..]).unwrap(), (21, vec![1, 0]));
}

fn rfc_server() -> Script {
    Script::new(&[
        &from_hex(SERVER_HELLO_RECORD),
        &from_hex(SERVER_FLIGHT_RECORD),
        &from_hex(NEW_SESSION_TICKET_RECORD),
        &from_hex(SERVER_DATA_RECORD),
        &from_hex(SERVER_ALERT_RECORD),
    ])
}

#[test]
fn replays_the_rfc8448_handshake() {
    let mut tls = connect_with(rfc_server(), &rfc_config(), &rfc_secrets()).unwrap();
    assert_eq!(tls.cipher_suite(), CipherSuite::Aes128GcmSha256);
    assert_eq!(tls.peer_certificates().len(), 1);
    let mut sent = from_hex(CLIENT_HELLO_RECORD);
    sent.extend_from_slice(&from_hex(CLIENT_FINISHED_RECORD));
    assert_eq!(tls.get_ref().output, sent);

    // Each part was timed, within the whole; the chain and CertificateVerify are RSA, which takes milliseconds.
    let times = tls.handshake_times();
    assert!(times.certificate_chain > Duration::ZERO && times.certificate_verify > Duration::ZERO);
    assert!(times.key_exchange > Duration::ZERO && times.key_schedule > Duration::ZERO);
    assert!(times.key_exchange + times.certificate_chain + times.certificate_verify + times.key_schedule <= times.total);

    tls.write_all(&from_hex(CLIENT_DATA)).unwrap();
    sent.extend_from_slice(&from_hex(CLIENT_DATA_RECORD));
    assert_eq!(tls.get_ref().output, sent);

    // The ticket is skipped; then the server's 50 bytes, then its close_notify.
    let mut received = Vec::new();
    tls.read_to_end(&mut received).unwrap();
    assert_eq!(received, from_hex(SERVER_DATA));

    tls.close().unwrap();
    sent.extend_from_slice(&from_hex(CLIENT_ALERT_RECORD));
    assert_eq!(tls.get_ref().output, sent);
    assert!(tls.write_all(b"more").is_err());
}

/// The RFC's server, whose stream has no bytes yet, by `WouldBlock`, once at each of `pauses`, as a non-blocking
/// socket has none until the rest of a record comes.
struct Paused {
    server: Script,
    pauses: Vec<usize>,
}

impl Read for Paused {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if let Some(&pause) = self.pauses.first() {
            if self.server.at == pause {
                self.pauses.remove(0);
                return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "no bytes yet".to_string()));
            }
            let room = pause - self.server.at;
            let length = buffer.len().min(room);
            return self.server.read(&mut buffer[..length]);
        }
        self.server.read(buffer)
    }
}

impl Write for Paused {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.server.write(data)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_read_that_the_stream_stops_goes_on_where_it_stopped() {
    // In the middle of the ticket, right after it, and in the middle of the data record.
    let ticket = from_hex(SERVER_HELLO_RECORD).len() + from_hex(SERVER_FLIGHT_RECORD).len();
    let data = ticket + from_hex(NEW_SESSION_TICKET_RECORD).len();
    let stream = Paused { server: rfc_server(), pauses: vec![ticket + 10, data, data + 20] };
    let mut tls = connect_with(stream, &rfc_config(), &rfc_secrets()).unwrap();
    let mut buffer = [0u8; 100];
    let mut stops = Vec::new();
    let received = loop {
        match tls.read(&mut buffer) {
            Ok(count) => break buffer[..count].to_vec(),
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                stops.push(tls.is_mid_record());
            }
        }
    };
    assert_eq!(stops, vec![true, false, true]);
    assert_eq!(received, from_hex(SERVER_DATA));
    assert!(!tls.is_mid_record());
    // Then close_notify, and the stream still writes.
    assert_eq!(tls.read(&mut buffer).unwrap(), 0);
    tls.write_all(b"after").unwrap();
}

#[test]
fn verifies_the_trace_with_the_chain_check_off() {
    let config = small_rsa(TlsConfig::new("server", Arc::new(TrustAnchors::new())).insecure_skip_verification());
    connect_with(rfc_server(), &config, &rfc_secrets()).unwrap();
}

#[test]
fn refuses_rfc8448s_1024_bit_key_with_keratines_algorithms() {
    // The anchor's key can't verify the certificate's own signature, as ring's algorithms can't.
    let config = TlsConfig::new("server", rfc_anchors()).verify_host_name(false).time(JAN_2018);
    let (error, alerts) = expect_failure(rfc_server(), &config);
    assert_eq!(error, TlsError::Certificate(CertificateError::InvalidSignatureForPublicKey));
    assert_eq!(alerts, vec![vec![2, BAD_CERTIFICATE]]);
    // Nor its CertificateVerify, by rsa_pss_rsae_sha256, when the chain isn't checked.
    let config = TlsConfig::new("server", rfc_anchors()).insecure_skip_verification();
    let (error, alerts) = expect_failure(rfc_server(), &config);
    assert_eq!(error.alert(), Some(DECRYPT_ERROR));
    assert_eq!(alerts, vec![vec![2, DECRYPT_ERROR]]);
}

/// The client's records after its ClientHello, opened with the RFC's client handshake key: what it sent on failure.
fn alerts_sent(output: &[u8]) -> Vec<Vec<u8>> {
    let rest = &output[from_hex(CLIENT_HELLO_RECORD).len()..];
    let mut protection = Protection::new(CipherSuite::Aes128GcmSha256, &from_hex(CLIENT_HANDSHAKE_SECRET)).unwrap();
    let mut alerts = Vec::new();
    let mut at = 0;
    while at + 5 <= rest.len() {
        let length = (rest[at + 3] as usize) << 8 | rest[at + 4] as usize;
        let (content_type, content) = protection.open(&rest[at..at + 5], &rest[at + 5..at + 5 + length]).unwrap();
        assert_eq!(content_type, 21);
        alerts.push(content);
        at += 5 + length;
    }
    alerts
}

fn expect_failure(server: Script, config: &TlsConfig) -> (TlsError, Vec<Vec<u8>>) {
    let mut server = server;
    let secrets = rfc_secrets();
    // Run the handshake on a borrowed script so that what the client sent can be read after.
    let error = match connect_with(&mut server, config, &secrets) {
        Ok(_) => panic!("the handshake should fail"),
        Err(error) => error,
    };
    (error, alerts_sent(&server.output))
}

#[test]
fn refuses_a_server_that_the_anchors_do_not_trust() {
    let config = TlsConfig::new("server", Arc::new(TrustAnchors::new())).verify_host_name(false).time(JAN_2018);
    let (error, alerts) = expect_failure(rfc_server(), &config);
    assert_eq!(error, TlsError::Certificate(CertificateError::UnknownIssuer));
    assert_eq!(alerts, vec![vec![2, UNKNOWN_CA]]);
}

#[test]
fn refuses_an_expired_server_certificate() {
    let config = rfc_config().time(1798761600);
    let (error, alerts) = expect_failure(rfc_server(), &config);
    assert!(matches!(error, TlsError::Certificate(CertificateError::CertExpired { .. })), "{:?}", error);
    assert_eq!(alerts, vec![vec![2, CERTIFICATE_EXPIRED]]);
}

#[test]
fn refuses_a_certificate_for_another_host() {
    let config = rfc_config().verify_host_name(true);
    let (error, alerts) = expect_failure(rfc_server(), &config);
    assert!(matches!(error, TlsError::Certificate(CertificateError::CertNotValidForName(_))), "{:?}", error);
    assert_eq!(alerts, vec![vec![2, CERTIFICATE_UNKNOWN]]);
}

#[test]
fn refuses_a_changed_record() {
    let mut flight = from_hex(SERVER_FLIGHT_RECORD);
    let last = flight.len() - 1;
    flight[last] ^= 1;
    let server = Script::new(&[&from_hex(SERVER_HELLO_RECORD), &flight]);
    let (error, alerts) = expect_failure(server, &rfc_config());
    assert_eq!(error.alert(), Some(BAD_RECORD_MAC));
    assert_eq!(alerts, vec![vec![2, BAD_RECORD_MAC]]);
}

#[test]
fn refuses_a_wrong_finished() {
    // Reseal the server's flight with one byte of its Finished changed.
    let suite = CipherSuite::Aes128GcmSha256;
    let mut flight = from_hex(SERVER_FLIGHT);
    let last = flight.len() - 1;
    flight[last] ^= 1;
    let mut server_keys = Protection::new(suite, &from_hex(SERVER_HANDSHAKE_SECRET)).unwrap();
    let record = server_keys.seal(22, &flight).unwrap();
    let server = Script::new(&[&from_hex(SERVER_HELLO_RECORD), &record]);
    let (error, alerts) = expect_failure(server, &rfc_config());
    assert_eq!(error.alert(), Some(DECRYPT_ERROR));
    assert_eq!(alerts, vec![vec![2, DECRYPT_ERROR]]);
}

#[test]
fn refuses_a_forged_certificate_verify() {
    // Change a byte of CertificateVerify's signature, which starts after EncryptedExtensions (40 bytes),
    // Certificate (445) and CertificateVerify's header, scheme and length (8).
    let suite = CipherSuite::Aes128GcmSha256;
    let mut flight = from_hex(SERVER_FLIGHT);
    flight[40 + 445 + 8 + 10] ^= 1;
    let mut server_keys = Protection::new(suite, &from_hex(SERVER_HANDSHAKE_SECRET)).unwrap();
    let record = server_keys.seal(22, &flight).unwrap();
    let server = Script::new(&[&from_hex(SERVER_HELLO_RECORD), &record]);
    let (error, alerts) = expect_failure(server, &rfc_config().insecure_skip_verification());
    assert_eq!(error.alert(), Some(DECRYPT_ERROR));
    assert_eq!(alerts, vec![vec![2, DECRYPT_ERROR]]);
}

#[test]
fn reads_handshake_messages_split_across_records() {
    // The server's flight in four records, one per message, and a middlebox ChangeCipherSpec first.
    let suite = CipherSuite::Aes128GcmSha256;
    let flight = from_hex(SERVER_FLIGHT);
    let mut server_keys = Protection::new(suite, &from_hex(SERVER_HANDSHAKE_SECRET)).unwrap();
    let mut records = vec![0x14u8, 0x03, 0x03, 0x00, 0x01, 0x01];
    for (start, end) in [(0, 40), (40, 300), (300, 485), (485, 621), (621, flight.len())] {
        records.extend_from_slice(&server_keys.seal(22, &flight[start..end]).unwrap());
    }
    let server = Script::new(&[&from_hex(SERVER_HELLO_RECORD), &records]);
    connect_with(server, &rfc_config(), &rfc_secrets()).unwrap();
}

/// A ServerHello or HelloRetryRequest record for the RFC's ClientHello, with these extensions.
fn server_hello_record(random: &[u8], session_id: &[u8], extensions: &[u8]) -> Vec<u8> {
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(random);
    body.push(session_id.len() as u8);
    body.extend_from_slice(session_id);
    body.extend_from_slice(&[0x13, 0x01, 0x00]);
    body.extend_from_slice(&[(extensions.len() >> 8) as u8, extensions.len() as u8]);
    body.extend_from_slice(extensions);
    let mut message = vec![2, 0, (body.len() >> 8) as u8, body.len() as u8];
    message.extend_from_slice(&body);
    let mut record = vec![22, 3, 3, (message.len() >> 8) as u8, message.len() as u8];
    record.extend_from_slice(&message);
    record
}

const RETRY_RANDOM: &str = "cf21ad74e59a6111be1d8c021e65b891c2a211167abb8c5e079e09e2c8a8339c";

fn plaintext_alert(output: &[u8]) -> Vec<u8> {
    output[output.len() - 7..].to_vec()
}

#[test]
fn refuses_a_server_without_tls13() {
    let server = Script::new(&[&server_hello_record(&[7u8; 32], &[], &[])]);
    let mut server = server;
    let error = connect_with(&mut server, &rfc_config(), &rfc_secrets()).err().unwrap();
    assert_eq!(error.alert(), Some(PROTOCOL_VERSION));
    assert_eq!(plaintext_alert(&server.output), vec![21, 3, 3, 0, 2, 2, PROTOCOL_VERSION]);
}

#[test]
fn refuses_a_retry_for_a_group_not_offered_or_already_shared() {
    // supported_versions TLS 1.3, and key_share asking for secp384r1, then for X25519, whose share was sent.
    for extensions in ["002b00020304003300020018", "002b0002030400330002001d"] {
        let mut server = Script::new(&[&server_hello_record(&from_hex(RETRY_RANDOM), &[], &from_hex(extensions))]);
        let mut secrets = rfc_secrets();
        secrets.hellos = Vec::new();
        let error = connect_with(&mut server, &rfc_config(), &secrets).err().unwrap();
        assert_eq!(error.alert(), Some(ILLEGAL_PARAMETER));
        assert_eq!(plaintext_alert(&server.output), vec![21, 3, 3, 0, 2, 2, ILLEGAL_PARAMETER]);
    }
}

#[test]
fn replays_the_rfc8448_retry_handshake() {
    let mut secrets = rfc_secrets();
    secrets.key_share_secret = array(RETRY_CLIENT_X25519_KEY);
    secrets.hellos = vec![from_hex(RETRY_FIRST_HELLO), from_hex(RETRY_SECOND_HELLO)];
    let server = Script::new(&[
        &from_hex(RETRY_REQUEST_RECORD),
        &from_hex(RETRY_SERVER_HELLO_RECORD),
        &from_hex(RETRY_SERVER_FLIGHT_RECORD),
        &from_hex(RETRY_SERVER_ALERT_RECORD),
    ]);
    let mut tls = connect_with(server, &rfc_config(), &secrets).unwrap();
    let mut sent = from_hex(RETRY_FIRST_HELLO_RECORD);
    sent.extend_from_slice(&from_hex(RETRY_SECOND_HELLO_RECORD));
    sent.extend_from_slice(&from_hex(RETRY_CLIENT_FINISHED_RECORD));
    assert_eq!(tls.get_ref().output, sent);
    let mut received = Vec::new();
    tls.read_to_end(&mut received).unwrap();
    assert!(received.is_empty());
    tls.close().unwrap();
    sent.extend_from_slice(&from_hex(RETRY_CLIENT_ALERT_RECORD));
    assert_eq!(tls.get_ref().output, sent);
}

#[test]
fn builds_the_second_hello_with_a_p256_share() {
    // The RFC's HelloRetryRequest, for a ClientHello built here with no session id: the second ClientHello carries
    // the P-256 share of the RFC's scalar and the server's cookie.
    let mut secrets = rfc_secrets();
    secrets.key_share_secret = array(RETRY_CLIENT_X25519_KEY);
    secrets.hellos = Vec::new();
    let mut server = Script::new(&[&from_hex(RETRY_REQUEST_RECORD)]);
    assert!(connect_with(&mut server, &rfc_config(), &secrets).is_err());
    let output = &server.output;
    let first_length = (output[3] as usize) << 8 | output[4] as usize;
    let second = &output[5 + first_length + 5..];
    let share = kera_ecc::p256_public_key(&array(RETRY_CLIENT_P256_KEY)).unwrap();
    let mut entry = vec![0x00u8, 0x17, 0x00, 0x41];
    entry.extend_from_slice(&share);
    assert!(contains(second, &entry));
    let request = from_hex(RETRY_REQUEST_RECORD);
    let cookie_at = find(&request, &[0x00, 0x2c]).unwrap();
    let cookie_length = (request[cookie_at + 2] as usize) << 8 | request[cookie_at + 3] as usize;
    assert!(contains(second, &request[cookie_at..cookie_at + 4 + cookie_length]));
    assert!(!contains(second, &kera_ecc::x25519_public_key(&array(RETRY_CLIENT_X25519_KEY))));
}

#[test]
fn answers_a_retry_with_a_cookie() {
    // supported_versions TLS 1.3 and a cookie "kera"; then the server says nothing more.
    let extensions = from_hex("002b00020304002c000600046b657261");
    let mut secrets = rfc_secrets();
    secrets.hellos = Vec::new();
    secrets.session_id = vec![9u8; 32];
    let record = server_hello_record(&from_hex(RETRY_RANDOM), &[9u8; 32], &extensions);
    let mut server = Script::new(&[&record]);
    let error = connect_with(&mut server, &rfc_config(), &secrets).err().unwrap();
    assert!(matches!(error, TlsError::Io(_)));
    // ClientHello, ChangeCipherSpec, then a second ClientHello with the cookie and the same key share.
    let output = &server.output;
    let first_length = (output[3] as usize) << 8 | output[4] as usize;
    let first = &output[5..5 + first_length];
    let after_first = &output[5 + first_length..];
    assert_eq!(after_first[..6].to_vec(), vec![20u8, 3, 3, 0, 1, 1]);
    let second = &after_first[6 + 5..];
    assert_eq!(after_first[6], 22);
    assert!(contains(second, &from_hex("002c000600046b657261")));
    assert!(!contains(first, &from_hex("002c0006")));
    // The same random and key share in both.
    assert_eq!(&first[6..38], &second[6..38]);
    let share = kera_ecc::x25519_public_key(&array(CLIENT_PRIVATE_KEY));
    assert!(contains(second, &share));
}

#[test]
fn refuses_an_oversized_record() {
    let mut server = Script::new(&[&[22, 3, 3, 0x40, 0x01]]);
    let error = connect_with(&mut server, &rfc_config(), &rfc_secrets()).err().unwrap();
    assert_eq!(error.alert(), Some(RECORD_OVERFLOW));
}

#[test]
fn reports_an_alert_from_the_server() {
    let mut server = Script::new(&[&[21, 3, 3, 0, 2, 2, HANDSHAKE_FAILURE]]);
    let error = connect_with(&mut server, &rfc_config(), &rfc_secrets()).err().unwrap();
    assert_eq!(error, TlsError::AlertReceived(HANDSHAKE_FAILURE));
}

#[test]
fn builds_a_client_hello() {
    let config = TlsConfig::new("www.example.com.", Arc::new(TrustAnchors::new()));
    let mut secrets = rfc_secrets();
    secrets.hellos = Vec::new();
    secrets.session_id = vec![5u8; 32];
    let mut server = Script::new(&[]);
    assert!(connect_with(&mut server, &config, &secrets).is_err());
    let hello = &server.output[5..];
    assert_eq!(server.output[..3].to_vec(), vec![22u8, 3, 1]);
    assert_eq!(hello[0], 1);
    // server_name with "www.example.com", without the trailing dot.
    assert!(contains(hello, b"\x00\x0fwww.example.com\x00"));
    // Suites: AES-128-GCM, ChaCha20-Poly1305, AES-256-GCM.
    assert!(contains(hello, &[0, 6, 0x13, 0x01, 0x13, 0x03, 0x13, 0x02]));
    // signature_algorithms: ECDSA on P-256 and P-384, RSA-PSS with SHA-256 and SHA-384, and PKCS #1 v1.5 for
    // certificates.
    let schemes = [0, 13, 0, 14, 0, 12, 4, 3, 5, 3, 8, 4, 8, 5, 4, 1, 5, 1];
    assert!(contains(hello, &schemes));

    // No server_name for an address.
    let config = TlsConfig::new("127.0.0.1", Arc::new(TrustAnchors::new()));
    let mut server = Script::new(&[]);
    assert!(connect_with(&mut server, &config, &secrets).is_err());
    assert!(!contains(&server.output, b"127.0.0.1"));
}

/// A leaf with a P-384 key, from `kera-webpki-algs/chains`' tests, where the script that made it is.
const P384_LEAF: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICNTCCAbugAwIBAgIUC5ptkVgBhh6yQVh2bfT7Umfp888wCgYIKoZIzj0EAwIw\n\
PzEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDElMCMGA1UEAwwcS2VyYSBUZXN0IFAt\n\
Mzg0IEludGVybWVkaWF0ZTAeFw0yNTAxMDEwMDAwMDBaFw0zNTAxMDEwMDAwMDBa\n\
MB8xHTAbBgNVBAMMFGxlYWYzODQua2VyYS5leGFtcGxlMHYwEAYHKoZIzj0CAQYF\n\
K4EEACIDYgAERrj1vl0F15iyTLRTDc6ZAdt+CA+E3vw1fQF0e0GxFyKNa8R00MVE\n\
oV2UHRgb5lx+GOMFSFH5APSHrc05lgfinrcdwqp+dgX5xQcnMSbToX4c8SyAyM3m\n\
01MIBj6IrWn5o4GXMIGUMAwGA1UdEwEB/wQCMAAwDgYDVR0PAQH/BAQDAgeAMBMG\n\
A1UdJQQMMAoGCCsGAQUFBwMBMB8GA1UdEQQYMBaCFGxlYWYzODQua2VyYS5leGFt\n\
cGxlMB0GA1UdDgQWBBTf4CO5B1/xQMYSh5lqhqdndhiMqjAfBgNVHSMEGDAWgBSJ\n\
RgYpc7/rjkyDzw/nqTsnAg6abjAKBggqhkjOPQQDAgNoADBlAjBNY44YDwP2B/Of\n\
PbA3C/w/MIhDB8lxImJzM3GgqhxzYxpjDiRswVs4It1NZU4vgL4CMQD+Li9MRMHW\n\
HDcE7r/7pbW7kvvJwD+8lGAsdeGvBMqgU0eE57OSAflDIcqNyt/PJL4=\n\
-----END CERTIFICATE-----\n";

/// CertificateVerify's signed content for the transcript hash SHA-384("Keratine CertificateVerify test"), signed with
/// that leaf's key by `openssl dgst -sha384 -sign leaf384.key` and by `openssl dgst -sha256 -sign leaf384.key`.
const P384_CERTIFICATE_VERIFY_SHA384: &str = concat!(
    "3065023071aced8a2919716bf5a1ae3d79a13e7271d494bd651c66f2e587ce9be6c14d65b6ed66ea847bf69ad3e7d067d6a0990f0231",
    "00f97eae14b0ef03c59e4465bd5dc3a58d9a5907cf1437b4d6339688ff43201907c6ad03999b16ecd2bf5464b89ce9b8eb",
);
const P384_CERTIFICATE_VERIFY_SHA256: &str = concat!(
    "3064023069014a536ddcc80d23372eed9162ec6fbe9d4175f53d4100ceb50f78952645814aff5f8499ccb223b22aa3ef9681da550230",
    "466feeadf9d9fe7acfa072a19efa13a85ddb11c32e29465df92e3bf2b718ad87974572f93339dfaeae99aa7faeae36a8",
);

#[test]
fn verifies_an_ecdsa_p384_certificate_verify() {
    let der = CertificateDer::from_pem_slice(P384_LEAF.as_bytes()).unwrap();
    let leaf = EndEntityCert::try_from(&der).unwrap();
    let algorithms = Algorithms::keratine();
    let transcript_hash = kera_sha::sha384(b"Keratine CertificateVerify test");
    let signature = from_hex(P384_CERTIFICATE_VERIFY_SHA384);
    verify_certificate_verify(&leaf, &algorithms, 0x0503, &signature, &transcript_hash).unwrap();

    let mut forged = signature.clone();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    let error = verify_certificate_verify(&leaf, &algorithms, 0x0503, &forged, &transcript_hash).err().unwrap();
    assert_eq!(error.alert(), Some(DECRYPT_ERROR));
    let other = kera_sha::sha384(b"another transcript");
    let error = verify_certificate_verify(&leaf, &algorithms, 0x0503, &signature, &other).err().unwrap();
    assert_eq!(error.alert(), Some(DECRYPT_ERROR));

    // A P-384 key's signature over SHA-256 is good ECDSA, but ecdsa_secp256r1_sha256 names P-256, so it is refused.
    let by_sha256 = from_hex(P384_CERTIFICATE_VERIFY_SHA256);
    let mut content = vec![0x20u8; 64];
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    content.push(0);
    content.extend_from_slice(&transcript_hash);
    leaf.verify_signature(kera_webpki_algs::ecdsa_p384_sha256(), &content, &by_sha256).unwrap();
    let error = verify_certificate_verify(&leaf, &algorithms, 0x0403, &by_sha256, &transcript_hash).err().unwrap();
    assert_eq!(error.alert(), Some(ILLEGAL_PARAMETER));
    // And ecdsa_secp384r1_sha384 with RFC 8448's RSA leaf is refused for the same reason, as is a scheme that wasn't
    // offered for CertificateVerify, such as rsa_pkcs1_sha256.
    let rfc = rfc_certificate();
    let rfc_leaf = EndEntityCert::try_from(&rfc).unwrap();
    let error = verify_certificate_verify(&rfc_leaf, &algorithms, 0x0503, &signature, &transcript_hash).err().unwrap();
    assert_eq!(error.alert(), Some(ILLEGAL_PARAMETER));
    let error = verify_certificate_verify(&rfc_leaf, &algorithms, 0x0401, &signature, &transcript_hash).err().unwrap();
    assert_eq!(error.alert(), Some(ILLEGAL_PARAMETER));
}

/// A P-256 leaf whose KeyUsage is keyAgreement alone, and the same key's leaf with digitalSignature, from the KeyUsage
/// PKI of `kera-webpki-algs/chains` (#34), as the hex of their DER.
const KEY_AGREEMENT_LEAF: &str = concat!(
    "308201eb30820191a0030201020214424216ac92a6d68673559b6b4874040ba6eae307300a06082a8648ce3d040302303c311630140603",
    "55040a0c0d4b65726174696e6520546573743122302006035504030c194b6572612054657374204b5520496e7465726d65646961746530",
    "1e170d3235303130313030303030305a170d3335303130313030303030305a301a3118301606035504030c0f6b752e6b6572612e657861",
    "6d706c653059301306072a8648ce3d020106082a8648ce3d03010703420004dc11a296f838ae5b413505154e48f78e4cd3ff571fa196e0",
    "88826af86f87c1b2ae08e6d3ac26a12dedde6a6cd250c4f9a5ceecf9c80b9df35b1837b9327ae49fa3819230818f300c0603551d130101",
    "ff04023000300e0603551d0f0101ff04040302030830130603551d25040c300a06082b06010505070301301a0603551d1104133011820f",
    "6b752e6b6572612e6578616d706c65301d0603551d0e04160414e73c2184b15cdb890fd7c45759789ec2bc9a1a09301f0603551d230418",
    "30168014d77f22e6023bc313890d7f662f1b00407ec6b419300a06082a8648ce3d040302034800304502206c059219d93c0dfe8d438c6b",
    "d29120b9eb4b96c2b248dc065097b9da10436f04022100e808a0274c36563f03ec73aa85e73c8fac910f76f2f8915150af22b5e07662e2",
);
const DIGITAL_SIGNATURE_LEAF: &str = concat!(
    "308201eb30820191a003020102021417bca467211a638f12343f6259c04e747eeb21fa300a06082a8648ce3d040302303c311630140603",
    "55040a0c0d4b65726174696e6520546573743122302006035504030c194b6572612054657374204b5520496e7465726d65646961746530",
    "1e170d3235303130313030303030305a170d3335303130313030303030305a301a3118301606035504030c0f6b752e6b6572612e657861",
    "6d706c653059301306072a8648ce3d020106082a8648ce3d03010703420004dc11a296f838ae5b413505154e48f78e4cd3ff571fa196e0",
    "88826af86f87c1b2ae08e6d3ac26a12dedde6a6cd250c4f9a5ceecf9c80b9df35b1837b9327ae49fa3819230818f300c0603551d130101",
    "ff04023000300e0603551d0f0101ff04040302078030130603551d25040c300a06082b06010505070301301a0603551d1104133011820f",
    "6b752e6b6572612e6578616d706c65301d0603551d0e04160414e73c2184b15cdb890fd7c45759789ec2bc9a1a09301f0603551d230418",
    "30168014d77f22e6023bc313890d7f662f1b00407ec6b419300a06082a8648ce3d04030203480030450221008ee01e7d01e8b531b126c8",
    "c2166b39cb43e603dfaf75921bca1116e00d7a38e7022041b813eef69879f1068565468d51a0989bef1e80b1fef186734693439f9bf02b",
);
/// CertificateVerify's signed content for the transcript hash SHA-256("Keratine CertificateVerify test"), signed with
/// those leaves' key by `openssl dgst -sha256 -sign`.
const KEY_USAGE_CERTIFICATE_VERIFY: &str = "3045022100fa585f4d63f585e34a990bbb8e361c6c26f7c8beebf64d177f77297cef712d250220690af63ee057cc1c7833275f0a7458a355474a33cca599e38d3a57ae00385df2";

/// RFC 8446 (4.4.2.2): a leaf's KeyUsage, if it has one, allows digitalSignature. A good signature by a leaf whose
/// KeyUsage doesn't is refused as a certificate error, with bad_certificate, and the same key's signature is taken
/// from a leaf that allows it.
#[test]
fn refuses_certificate_verify_by_a_leaf_without_digital_signature() {
    let algorithms = Algorithms::keratine();
    let transcript_hash = kera_sha::sha256(b"Keratine CertificateVerify test");
    let signature = from_hex(KEY_USAGE_CERTIFICATE_VERIFY);
    let der = CertificateDer::from(from_hex(DIGITAL_SIGNATURE_LEAF));
    let leaf = EndEntityCert::try_from(&der).unwrap();
    verify_certificate_verify(&leaf, &algorithms, 0x0403, &signature, &transcript_hash).unwrap();
    let der = CertificateDer::from(from_hex(KEY_AGREEMENT_LEAF));
    let leaf = EndEntityCert::try_from(&der).unwrap();
    let error = verify_certificate_verify(&leaf, &algorithms, 0x0403, &signature, &transcript_hash).err().unwrap();
    assert_eq!(error, TlsError::Certificate(CertificateError::KeyUsageMissingDigitalSignature));
    assert_eq!(error.alert(), Some(BAD_CERTIFICATE));
}

// ---- ALPN (RFC 7301)

#[test]
fn offers_alpn_protocols_in_the_client_hello() {
    let mut secrets = rfc_secrets();
    secrets.hellos = Vec::new();
    let config = TlsConfig::new("example.com", Arc::new(TrustAnchors::new())).alpn_protocols(&[b"h2", b"http/1.1"]);
    let mut server = Script::new(&[]);
    assert!(connect_with(&mut server, &config, &secrets).is_err());
    // application_layer_protocol_negotiation (16): a list of 12 bytes, "h2" and "http/1.1", each after its length.
    assert!(contains(&server.output, b"\x00\x10\x00\x0e\x00\x0c\x02h2\x08http/1.1"));

    // None is offered by default.
    let config = TlsConfig::new("example.com", Arc::new(TrustAnchors::new()));
    let mut server = Script::new(&[]);
    assert!(connect_with(&mut server, &config, &secrets).is_err());
    assert!(!contains(&server.output, b"http/1.1"));
}

#[test]
fn refuses_an_alpn_name_that_cannot_be_sent() {
    let mut secrets = rfc_secrets();
    secrets.hellos = Vec::new();
    let long = [b'a'; 256];
    let empty: &[u8] = b"";
    for names in [vec![empty], vec![&long[..]]] {
        let config = TlsConfig::new("example.com", Arc::new(TrustAnchors::new())).alpn_protocols(&names);
        let mut server = Script::new(&[]);
        let error = connect_with(&mut server, &config, &secrets).err().unwrap();
        assert_eq!(error.alert(), Some(INTERNAL_ERROR));
        // No ClientHello went out, only the alert.
        assert!(!contains(&server.output, b"example.com"));
    }
}

/// EncryptedExtensions' body with these extensions, each a type and its data.
fn encrypted_extensions(extensions: &[(u16, &[u8])]) -> Vec<u8> {
    let mut list = Vec::new();
    for (extension_type, data) in extensions {
        list.extend_from_slice(&extension_type.to_be_bytes());
        list.extend_from_slice(&(data.len() as u16).to_be_bytes());
        list.extend_from_slice(data);
    }
    let mut body = (list.len() as u16).to_be_bytes().to_vec();
    body.extend_from_slice(&list);
    body
}

#[test]
fn reads_the_protocol_that_the_server_chose() {
    let offered = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let body = encrypted_extensions(&[(0, b""), (16, b"\x00\x09\x08http/1.1")]);
    assert_eq!(read_encrypted_extensions(&body, &offered).unwrap(), Some(b"http/1.1".to_vec()));

    // A server may choose none.
    let body = encrypted_extensions(&[(0, b"")]);
    assert_eq!(read_encrypted_extensions(&body, &offered).unwrap(), None);
    assert_eq!(read_encrypted_extensions(&encrypted_extensions(&[]), &[]).unwrap(), None);
}

#[test]
fn refuses_an_alpn_answer_that_breaks_the_rules() {
    let offered = vec![b"http/1.1".to_vec()];
    let cases: [(&[u8], &[Vec<u8>], u8); 6] = [
        // Not offered at all.
        (b"\x00\x09\x08http/1.1", &[], UNSUPPORTED_EXTENSION),
        // A protocol that wasn't offered.
        (b"\x00\x03\x02h2", &offered, ILLEGAL_PARAMETER),
        // Two protocols, an empty list, an empty name, and bytes after the list.
        (b"\x00\x0c\x08http/1.1\x02h2", &offered, DECODE_ERROR),
        (b"\x00\x00", &offered, DECODE_ERROR),
        (b"\x00\x01\x00", &offered, DECODE_ERROR),
        (b"\x00\x09\x08http/1.1\x00", &offered, DECODE_ERROR),
    ];
    for (data, offered, alert) in cases {
        let body = encrypted_extensions(&[(16, data)]);
        let error = read_encrypted_extensions(&body, offered).err().unwrap();
        assert_eq!(error.alert(), Some(alert), "{:?}", data);
    }

    // An extension twice.
    let body = encrypted_extensions(&[(16, b"\x00\x09\x08http/1.1"), (16, b"\x00\x09\x08http/1.1")]);
    assert_eq!(read_encrypted_extensions(&body, &offered).err().unwrap().alert(), Some(ILLEGAL_PARAMETER));
    let body = encrypted_extensions(&[(0, b""), (0, b"")]);
    assert_eq!(read_encrypted_extensions(&body, &offered).err().unwrap().alert(), Some(ILLEGAL_PARAMETER));
}

// ---- Trust anchors from PEM

/// The P-384 root that `P384_LEAF`'s intermediate chains to, from `kera-webpki-algs/chains`' tests.
pub(crate) const P384_ROOT: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICETCCAZigAwIBAgIUJQzWqingsXhxnRJBk8EV4/BcORQwCgYIKoZIzj0EAwMw\n\
NzEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDEdMBsGA1UEAwwUS2VyYSBUZXN0IFAt\n\
Mzg0IFJvb3QwIBcNMjUwMTAxMDAwMDAwWhgPMjA1NTAxMDEwMDAwMDBaMDcxFjAU\n\
BgNVBAoMDUtlcmF0aW5lIFRlc3QxHTAbBgNVBAMMFEtlcmEgVGVzdCBQLTM4NCBS\n\
b290MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEdSz95jQweVZ9xSx20kNWsetV95ns\n\
6ZuDTrdfzS4qB9hmh9Q3LBMdxFHgEpVOXlbnTRJbop7/K1Dws3WLhp8CcnRkETlm\n\
faLbd+jrBLQWt+IOajXxRf0qN0geFgFxiEDHo2MwYTAdBgNVHQ4EFgQULmAgva78\n\
re6Txe6oRdFNolA2C6IwHwYDVR0jBBgwFoAULmAgva78re6Txe6oRdFNolA2C6Iw\n\
DwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwCgYIKoZIzj0EAwMDZwAw\n\
ZAIwX/o/0qJFZPYXaZ7OFaiy4f2hTemaYtzmRQvdVB/c2LGAAsovKrP6wFYNolIo\n\
ZDLVAjAaMKPHqdQJvjRunkdLeDmF3NzIUrLXZ3ri2bVyuGb05FN4tzePAjdZ88Xa\n\
dh7W3YY=\n\
-----END CERTIFICATE-----\n";

#[test]
fn reads_a_bundle_and_skips_what_it_cannot_read() {
    let mut text = String::new();
    text.push_str("Kera Test P-384 Root\n");
    text.push_str(P384_ROOT);
    text.push_str("-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n");
    text.push_str("-----BEGIN PRIVATE KEY-----\nMAA=\n-----END PRIVATE KEY-----\n");
    text.push_str("\r\n");
    text.push_str(&P384_LEAF.replace('\n', "\r\n"));
    let anchors = TrustAnchors::from_pem(&text).unwrap();
    // The block that isn't a certificate is skipped and counted; the private key is no certificate block at all.
    assert_eq!(anchors.len(), 2);
    assert_eq!(anchors.skipped(), 1);
    assert_eq!(TlsConfig::new("example.com", Arc::new(anchors)).trust_anchor_count(), 2);

    assert_eq!(TrustAnchors::from_pem("no PEM here\n").unwrap().len(), 0);
    // A text that isn't PEM is an error: a block with no end line, or a body that isn't base64.
    assert!(matches!(TrustAnchors::from_pem("-----BEGIN CERTIFICATE-----\nMAA=\n"), Err(AnchorsError::Pem(_))));
    let mut unterminated = String::from(P384_ROOT);
    unterminated.push_str("-----BEGIN CERTIFICATE-----\n");
    assert!(matches!(TrustAnchors::from_pem(&unterminated), Err(AnchorsError::Pem(_))));
    assert!(matches!(
        TrustAnchors::from_pem("-----BEGIN CERTIFICATE-----\nnot*base64\n-----END CERTIFICATE-----\n"),
        Err(AnchorsError::Pem(_))
    ));
}

#[test]
fn adds_a_certificate_that_webpki_reads() {
    let mut anchors = TrustAnchors::new();
    assert!(anchors.is_empty());
    anchors.add(&rfc_certificate()).unwrap();
    assert_eq!(anchors.len(), 1);
    let error = anchors.add(&CertificateDer::from(vec![0x30, 0x00])).unwrap_err();
    assert!(matches!(error, AnchorsError::Certificate(_)), "{:?}", error);
    assert_eq!(anchors.len(), 1);
    let error = TrustAnchors::from_pem_file("/nonexistent/kera-tls/bundle.pem").unwrap_err();
    assert!(matches!(error, AnchorsError::Io(_)), "{:?}", error);
}

#[test]
fn generates_fresh_secrets_with_a_p256_scalar_in_range() {
    let first = ClientSecrets::generate().unwrap();
    let second = ClientSecrets::generate().unwrap();
    assert!(kera_ecc::p256_public_key(&first.p256_secret).is_ok());
    assert!(kera_ecc::p256_public_key(&second.p256_secret).is_ok());
    assert_eq!(first.session_id.len(), 32);
    assert!(first.hellos.is_empty());
    assert_ne!(first.random, second.random);
    assert_ne!(first.session_id, second.session_id);
    assert_ne!(first.key_share_secret, second.key_share_secret);
    assert_ne!(first.p256_secret, second.p256_secret);
}

/// `connect` draws its own secrets, so two ClientHellos to a server that then says nothing differ in their random
/// and session id; the handshake ends with an error of the transport, and no alert.
#[test]
fn connect_sends_a_client_hello_of_its_own_secrets() {
    let mut hellos = Vec::new();
    for _ in 0..2 {
        let mut server = Script::new(&[]);
        let error = match connect(&mut server, &rfc_config()) {
            Ok(_) => panic!("the handshake should fail"),
            Err(error) => error,
        };
        assert!(matches!(error, TlsError::Io(_)), "{:?}", error);
        let output = server.output;
        // A record of a handshake message, ClientHello, saying TLS 1.0, and no more.
        assert_eq!(output[..3].to_vec(), vec![22u8, 0x03, 0x01]);
        assert_eq!(output.len(), 5 + ((output[3] as usize) << 8 | output[4] as usize));
        assert_eq!(output[5], 1);
        // The random, then a session id of 32 bytes.
        assert_eq!(output[43], 32);
        hellos.push(output[11..76].to_vec());
    }
    assert_ne!(hellos[0][..32].to_vec(), hellos[1][..32].to_vec());
    assert_ne!(hellos[0][33..].to_vec(), hellos[1][33..].to_vec());
}

// server: create an ephemeral x25519 key pair: private key
const SERVER_PRIVATE_KEY: &str = "b1580eeadf6dd589b8ef4f2d5652578cc810e9980191ec8d058308cea216a21e";

/// The handshake messages in the server's records after its ServerHello, opened with the RFC's server handshake key.
fn server_flight_messages(records: &[u8]) -> Vec<Vec<u8>> {
    let mut protection = Protection::new(CipherSuite::Aes128GcmSha256, &from_hex(SERVER_HANDSHAKE_SECRET)).unwrap();
    let mut content = Vec::new();
    let mut at = 0;
    while at < records.len() {
        let length = (records[at + 3] as usize) << 8 | records[at + 4] as usize;
        let (content_type, opened) = protection.open(&records[at..at + 5], &records[at + 5..at + 5 + length]).unwrap();
        assert_eq!(content_type, 22);
        content.extend_from_slice(&opened);
        at += 5 + length;
    }
    let mut messages = Vec::new();
    let mut at = 0;
    while at < content.len() {
        let length = (content[at + 1] as usize) << 16 | (content[at + 2] as usize) << 8 | content[at + 3] as usize;
        messages.push(content[at..at + 4 + length].to_vec());
        at += 4 + length;
    }
    messages
}

#[test]
fn serves_rfc8448s_client_hello() {
    // With the trace's server random and X25519 key, the server answers the trace's ClientHello with the trace's
    // ServerHello, byte for byte, and its key schedule gives the trace's handshake secrets: its flight opens under
    // the RFC's server handshake key, its Finished is the one that key's secret gives, and it takes a Finished made
    // with the RFC's client handshake secret. The flight itself is this server's: its certificate is P-256, where
    // the trace's is RSA.
    let server_hello = from_hex(SERVER_HELLO);
    let mut random = [0u8; 32];
    random.copy_from_slice(&server_hello[6..38]);
    let secrets = crate::server::ServerSecrets {
        random,
        x25519_secret: array(SERVER_PRIVATE_KEY),
        p256_secret: array(RETRY_CLIENT_P256_KEY),
    };
    let config = Arc::new(crate::tests_server::server_config());
    let mut server = ServerConnection::with_secrets(&config, secrets);
    server.received(&from_hex(CLIENT_HELLO_RECORD)).unwrap();
    assert_eq!(server.server_name(), Some("server"));
    let output = server.take_output();
    let hello_record = from_hex(SERVER_HELLO_RECORD);
    assert_eq!(&output[..hello_record.len()], &hello_record[..]);

    let messages = server_flight_messages(&output[hello_record.len()..]);
    let types: Vec<u8> = messages.iter().map(|message| message[0]).collect();
    assert_eq!(types, vec![8, 11, 15, 20]);
    let mut transcript = from_hex(CLIENT_HELLO);
    transcript.extend_from_slice(&server_hello);
    transcript.extend_from_slice(&messages[0]);
    transcript.extend_from_slice(&messages[1]);
    let leaf_der = config.certificate_chain()[0].clone();
    let leaf = EndEntityCert::try_from(&leaf_der).unwrap();
    let mut reader = Reader::new(&messages[2][4..]);
    let scheme = reader.u16().unwrap();
    let signature = reader.vec16().unwrap();
    verify_certificate_verify(&leaf, &Algorithms::keratine(), scheme, signature, &Hash::Sha256.digest(&transcript)).unwrap();
    transcript.extend_from_slice(&messages[2]);
    let expected = finished_data(Hash::Sha256, &from_hex(SERVER_HANDSHAKE_SECRET), &Hash::Sha256.digest(&transcript)).unwrap();
    assert_eq!(&messages[3][4..], &expected[..]);
    transcript.extend_from_slice(&messages[3]);

    let verify_data = finished_data(Hash::Sha256, &from_hex(CLIENT_HANDSHAKE_SECRET), &Hash::Sha256.digest(&transcript)).unwrap();
    let mut client = Protection::new(CipherSuite::Aes128GcmSha256, &from_hex(CLIENT_HANDSHAKE_SECRET)).unwrap();
    let finished = client.seal(22, &crate::codec::handshake_message(20, &verify_data)).unwrap();
    server.received(&finished).unwrap();
    assert!(!server.is_handshaking());
}

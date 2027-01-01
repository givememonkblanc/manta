//! CloudFormation is responsible for rollback after the local process exits.
use super::{Release, hash};
use serde_json::{Value, json};

fn attr(id: &str, field: &str) -> Value {
    json!({"Fn::GetAtt":[id,field]})
}

pub fn store() -> Value {
    json!({"Resources":{"Artifacts":{"Type":"AWS::S3::Bucket","Properties":{
        "BucketEncryption":{"ServerSideEncryptionConfiguration":[{"ServerSideEncryptionByDefault":{"SSEAlgorithm":"AES256"}}]},
        "PublicAccessBlockConfiguration":{"BlockPublicAcls":true,"BlockPublicPolicy":true,"IgnorePublicAcls":true,"RestrictPublicBuckets":true},
        "VersioningConfiguration":{"Status":"Enabled"}
    },"DeletionPolicy":"Retain","UpdateReplacePolicy":"Retain"}},
    "Outputs":{"Bucket":{"Value":{"Ref":"Artifacts"}}}})
}

fn postgres(r: &mut Value, rel: &Release) {
    r["Secondary"] = json!({"Type":"AWS::EC2::Subnet","Properties":{"VpcId":{"Ref":"Vpc"},
        "CidrBlock":"10.73.2.0/24","AvailabilityZone":{"Fn::Select":[1,{"Fn::GetAZs":""}]}}});
    r["DbSubnets"] = json!({"Type":"AWS::RDS::DBSubnetGroup","Properties":{
        "DBSubnetGroupDescription":"Isolated PostgreSQL","SubnetIds":[{"Ref":"Private"},{"Ref":"Secondary"}]}});
    r["DbGroup"] = json!({"Type":"AWS::EC2::SecurityGroup","Properties":{
        "GroupDescription":"Only Manta web instances","VpcId":{"Ref":"Vpc"},
        "SecurityGroupIngress":[{"IpProtocol":"tcp","FromPort":5432,"ToPort":5432,"SourceSecurityGroupId":{"Ref":"WebGroup"}}]}});
    for id in ["AdminSecret", "AppSecret"] {
        r[id] = json!({"Type":"AWS::SecretsManager::Secret","DeletionPolicy":"Retain","UpdateReplacePolicy":"Retain","Properties":{
            "GenerateSecretString":{"PasswordLength":32,"ExcludePunctuation":true}}});
    }
    let mut properties = json!({"Engine":"postgres","DBInstanceClass":"db.t4g.micro","DBSubnetGroupName":{"Ref":"DbSubnets"},
        "VPCSecurityGroups":[{"Ref":"DbGroup"}],"PubliclyAccessible":false,"BackupRetentionPeriod":7,
        "CopyTagsToSnapshot":true,"StorageType":"gp3","AutoMinorVersionUpgrade":true});
    if rel.restore.is_empty() {
        properties["StorageEncrypted"] = json!(true);
        properties["AllocatedStorage"] = json!("20");
        properties["MasterUsername"] = json!("mantaadmin");
        properties["MasterUserPassword"] = json!({"Fn::Join":["",["{{resolve:secretsmanager:",{"Ref":"AdminSecret"},":SecretString}}"]]});
    } else {
        properties["DBSnapshotIdentifier"] = json!(rel.restore);
    }
    // Unique logical IDs allow another restore from the same source without overwriting a live DB.
    r[&rel.db_key] = json!({"Type":"AWS::RDS::DBInstance","Properties":properties,
        "UpdateReplacePolicy":"Retain","DeletionPolicy":"Retain"});
}

pub fn service(rel: &Release) -> Value {
    let mut t: Value =
        serde_json::from_str(include_str!("network.json")).expect("embedded network");
    let r = &mut t["Resources"];
    let web = format!("Server{}", rel.id);
    let origin = format!("Origin{}", rel.id);
    let db = &rel.db_key;
    let pg = !db.is_empty();
    r["WebGroup"] = json!({"Type":"AWS::EC2::SecurityGroup","Properties":{
        "GroupDescription":"CloudFront only","VpcId":{"Ref":"Vpc"},
        "SecurityGroupIngress":[{"IpProtocol":"tcp","FromPort":80,"ToPort":80,"SourcePrefixListId":rel.prefix}]}});
    let mut policy = vec![
        json!({"Effect":"Allow","Action":"s3:GetObject","Resource":format!("arn:aws:s3:::{}/*",rel.bucket)}),
        json!({"Effect":"Allow","Action":"cloudformation:SignalResource","Resource":{"Ref":"AWS::StackId"}}),
    ];
    let mut vars = json!({"Stack":{"Ref":"AWS::StackName"},"Db":"","Admin":"","App":""});
    if pg {
        postgres(r, rel);
        policy.push(json!({"Effect":"Allow","Action":"secretsmanager:GetSecretValue","Resource":[{"Ref":"AdminSecret"},{"Ref":"AppSecret"}]}));
        vars["Db"] = attr(db, "Endpoint.Address");
        vars["Admin"] = json!({"Ref":"AdminSecret"});
        vars["App"] = json!({"Ref":"AppSecret"});
    }
    r["Role"] = json!({"Type":"AWS::IAM::Role","Properties":{
        "AssumeRolePolicyDocument":{"Version":"2012-10-17","Statement":[{"Effect":"Allow",
            "Principal":{"Service":"ec2.amazonaws.com"},"Action":"sts:AssumeRole"}]},
        "Policies":[{"PolicyName":"manta","PolicyDocument":{"Version":"2012-10-17","Statement":policy}}]}});
    let script = format!(
        "#!/bin/bash\nstack='${{Stack}}'\ndb='${{Db}}'\nadmin='${{Admin}}'\nusersecret='${{App}}'\nserver='{}'\nbucket='{}'\nbundle='{}'\nkind='{}'\nport={}\nprobe='{}'\n{}",
        web,
        rel.bucket,
        rel.bundle,
        rel.kind,
        rel.port,
        rel.probe,
        include_str!("bootstrap.sh").replace("\r\n", "\n")
    );
    r[&web] = json!({"Type":"AWS::EC2::Instance","DependsOn":["Route","Association","EdgeAssociation","EdgeRoute"],
        "CreationPolicy":{"ResourceSignal":{"Timeout":"PT25M","Count":1}},
        "Properties":{"InstanceType":"t3.small","ImageId":{"Ref":"Image"},
          "LaunchTemplate":{"LaunchTemplateId":{"Ref":"Launch"},"Version":attr("Launch","LatestVersionNumber")},
          "SubnetId":{"Ref":"Private"},"SecurityGroupIds":[{"Ref":"WebGroup"}],"IamInstanceProfile":{"Ref":"Profile"},
          "UserData":{"Fn::Base64":{"Fn::Sub":[script,vars]}}}});
    r[&origin] = json!({"Type":"AWS::CloudFront::VpcOrigin","Properties":{"VpcOriginEndpointConfig":{
        "Name":format!("manta-{}-{}",rel.name,rel.id),"Arn":{"Fn::Join":["",["arn:aws:ec2:us-east-1:",{"Ref":"AWS::AccountId"},":instance/",{"Ref":web}]]},
        "HTTPPort":80,"HTTPSPort":443,"OriginProtocolPolicy":"http-only","OriginSSLProtocols":["TLSv1.2"]}}});
    let mut dist = json!({"Enabled":true,"IPV6Enabled":false,
        "Origins":[{"Id":"app","DomainName":attr(&web,"PrivateDnsName"),"VpcOriginConfig":{"VpcOriginId":attr(&origin,"Id")}}],
        "DefaultCacheBehavior":{"TargetOriginId":"app","ViewerProtocolPolicy":"redirect-to-https",
        "AllowedMethods":["GET","HEAD","OPTIONS","PUT","PATCH","POST","DELETE"],
        "CachePolicyId":"4135ea2d-6df8-44a3-9df3-4b5a84be39ad","OriginRequestPolicyId":"216adef6-5c7f-47e4-b989-5492eafa07d3"}});
    let mut host = attr("Edge", "DomainName");
    if !rel.domain.is_empty() {
        host = json!(rel.domain);
        r["Certificate"] = json!({"Type":"AWS::CertificateManager::Certificate","Properties":{
            "DomainName":host,"ValidationMethod":"DNS","DomainValidationOptions":[{"DomainName":host,"HostedZoneId":rel.zone}]}});
        dist["Aliases"] = json!([host]);
        dist["ViewerCertificate"] = json!({"AcmCertificateArn":{"Ref":"Certificate"},"SslSupportMethod":"sni-only","MinimumProtocolVersion":"TLSv1.2_2021"});
        r["Dns"] = json!({"Type":"AWS::Route53::RecordSet","Properties":{
            "HostedZoneId":rel.zone,"Name":host,"Type":"A","AliasTarget":{"DNSName":attr("Edge","DomainName"),"HostedZoneId":"Z2FDTNDATAQYW2"}}});
    }
    r["Edge"] =
        json!({"Type":"AWS::CloudFront::Distribution","Properties":{"DistributionConfig":dist}});
    t["Outputs"] = json!({"Host":{"Value":host},"Server":{"Value":{"Ref":web}},
        "Release":{"Value":serde_json::to_string(rel).unwrap()}});
    if pg {
        t["Outputs"]["Database"] = json!({"Value":{"Ref":db}});
    }
    t
}

pub fn revision() -> String {
    hash(
        [
            include_str!("network.json"),
            include_str!("bootstrap.sh"),
            include_str!("stack.rs"),
        ]
        .join("")
        .replace("\r\n", "\n"),
    )
}

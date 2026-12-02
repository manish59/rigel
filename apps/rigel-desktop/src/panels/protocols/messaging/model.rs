//! Messaging view-model: sources, connection forms and their mapping to the
//! engine crates. Pure logic, unit tested.

/// A messaging system the window can talk to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// Redis commands, pub/sub and streams.
    Redis,
    /// MQTT.
    Mqtt,
    /// AMQP 0-9-1 (RabbitMQ).
    Amqp,
    /// NATS and JetStream.
    Nats,
    /// AWS SQS.
    Sqs,
    /// AWS SNS.
    Sns,
    /// Google Cloud Pub/Sub.
    PubSub,
    /// Azure Service Bus.
    ServiceBus,
}

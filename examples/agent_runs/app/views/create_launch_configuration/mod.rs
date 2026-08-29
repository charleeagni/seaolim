use seaolim::ViewSerializers;

use super::super::entities::launch_configurations;
use super::super::serializers::LaunchConfigurationSerializer;

pub fn bindings() -> ViewSerializers {
    ViewSerializers::default()
        .serializer::<launch_configurations::ActiveModel, _>(LaunchConfigurationSerializer)
}

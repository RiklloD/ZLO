using UnrealBuildTool;

public class ZloBridge : ModuleRules
{
    public ZloBridge(ReadOnlyTargetRules Target) : base(Target)
    {
        PCHUsage = PCHUsageMode.UseExplicitOrSharedPCHs;
        PublicDependencyModuleNames.AddRange(new[] { "Core", "CoreUObject", "Engine", "InputCore" });
        PrivateDependencyModuleNames.AddRange(new[] { "HTTP", "Json", "ImageWrapper", "RenderCore", "Slate", "SlateCore" });
    }
}

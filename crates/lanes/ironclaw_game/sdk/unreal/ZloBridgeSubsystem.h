// ZLO Game Bridge for Unreal Engine 5. `play` writes zlo/local/link.json; Play In Editor reads it.
//
//   float Height = UZloBridgeSubsystem::Tune(TEXT("Jump/height"), 420.f);   a number to turn while playing
//   UZloBridgeSubsystem::Event(this, TEXT("hit"), TEXT("Knight hits Rat for 12"));
//
// Entities are actors with the tag `zlo`, else every pawn. State to go back to: actors with the tag `zlo_state`, whose
// transform and `SaveGame` properties are kept.
#pragma once

#include "CoreMinimal.h"
#include "Subsystems/GameInstanceSubsystem.h"
#include "Tickable.h"
#include "ZloBridgeSubsystem.generated.h"

class FJsonObject;
class FJsonValue;

UCLASS()
class ZLOBRIDGE_API UZloBridgeSubsystem : public UGameInstanceSubsystem, public FTickableGameObject
{
    GENERATED_BODY()

public:
    virtual void Initialize(FSubsystemCollectionBase& Collection) override;
    virtual void Deinitialize() override;

    virtual void Tick(float DeltaTime) override;
    virtual bool IsTickable() const override { return bLinked; }
    virtual bool IsTickableWhenPaused() const override { return true; }
    virtual TStatId GetStatId() const override { RETURN_QUICK_DECLARE_CYCLE_STAT(UZloBridgeSubsystem, STATGROUP_Tickables); }
    virtual UWorld* GetTickableGameObjectWorld() const override { return GetWorld(); }

    UFUNCTION(BlueprintCallable, Category = "ZLO")
    static float Tune(const FString& Name, float Value);

    UFUNCTION(BlueprintCallable, Category = "ZLO", meta = (WorldContext = "Context"))
    static void Event(const UObject* Context, const FString& Kind, const FString& Text);

private:
    struct FTune { float Value; float First; float Min; float Max; };
    static TMap<FString, FTune>& Tunes();

    using FObject = TSharedPtr<FJsonObject>;
    void Say(const FObject& Message);
    void Flush();
    void Listen();
    void Obey(const FObject& Order);
    void Answer(int64 Id, const TSharedPtr<FJsonValue>& Value, const FString& Why = FString());
    void Hold(bool bOn);
    void TellTunes();
    void Picture(int32 Wide);
    double At() const { return Frame * 1000.0 / 60.0; }
    FObject Now() const;
    FObject Snapshot() const;
    void Load(const FObject& State);
    TArray<AActor*> There() const;
    FObject Describe(AActor* Actor) const;
    bool Box(const AActor* Actor, FBox2D& Out) const;

    FString Url, Key;
    bool bLinked = false, bSending = false, bFilming = false;
    int64 Frame = 0, HoldAt = 0;
    double Clock = 0, Measured = 0, Kept = 0, Filmed = 0, StreamUntil = 0;
    float Fps = 30, Owed = 0;
    int32 Width = 480, Told = 0;
    TArray<FObject> Queue;
    TArray<TSharedPtr<FJsonValue>> Costs;
    TArray<int64> Shots;
    TArray<TPair<int64, TFunction<void()>>> Due;
};

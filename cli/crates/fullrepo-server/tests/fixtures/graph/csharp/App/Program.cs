global using Services;
using Time = Services.Clock;
using static Services.Clock;
namespace App;

public class Program : Base, IRunner {
    public void Run(dynamic obj) {
        Time.Read();
        Read();
        obj.Read();
        new Clock();
        Activator.CreateInstance(type);
        obj.GetType().GetMethod("Read");
        Duplicate();
    }
}
